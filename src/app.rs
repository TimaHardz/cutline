use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

use egui::{Key, Modifiers, RichText, TextureHandle, TextureOptions};

use crate::export;
use crate::export_dialog::ExportDialog;
use crate::layout;
use crate::model::{ClipRef, Copied, History, Timeline, TrackKind};
use crate::player::{Player, Scene};
use crate::probe::{self, MediaInfo};
use crate::project::{self, Canvas, ProjectFile};
use crate::theme;
use crate::timeline::{ClipAction, TimelineView};
use crate::updater::{self, CheckResult};

pub(crate) enum UpdateState {
    Disabled,
    Checking(Receiver<CheckResult>),
    UpToDate,
    /// Downloading and installing a new version; the app restarts when done.
    Installing {
        version: String,
        progress: Arc<std::sync::Mutex<updater::Progress>>,
        result: Receiver<String>,
    },
    Failed(String),
}

pub(crate) struct ImportResult {
    path: PathBuf,
    result: Result<MediaInfo, String>,
}

/// What "saved" means: the project as it was last written to disk.
type SavedState = (Timeline, Option<Canvas>, [u8; 3]);

const AUTOSAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

pub struct CutlineApp {
    pub(crate) update: UpdateState,
    pub(crate) thumbs: crate::thumbs::Thumbnails,
    pub(crate) proxies: crate::proxy::Proxies,
    pub(crate) quality: crate::player::Quality,
    /// Size of the preview on screen, in physical pixels.
    pub(crate) preview_px: (u32, u32),
    /// Media bin selection (paths, in click order).
    pub(crate) bin_selected: Vec<PathBuf>,
    /// Rubber-band selection in the media bin: start point and what was selected before.
    pub(crate) bin_marquee: Option<(egui::Pos2, Vec<PathBuf>)>,
    /// Clip whose crop is being edited in the preview.
    pub(crate) crop_mode: Option<u64>,
    pub(crate) media: Vec<Arc<MediaInfo>>,
    pub(crate) errors: Vec<String>,
    pub(crate) import_tx: Sender<ImportResult>,
    pub(crate) import_rx: Receiver<ImportResult>,
    pub(crate) pending_imports: usize,
    /// Files passed on the command line go straight onto the timeline.
    pub(crate) auto_add: Vec<PathBuf>,
    pub(crate) ffmpeg_version: String,

    pub(crate) timeline: Timeline,
    pub(crate) history: History,
    /// Clips from the last cut or copy.
    copied: Copied,
    /// Output canvas: taken from the first video added, changeable in the inspector.
    pub(crate) canvas: Option<Canvas>,
    pub(crate) background: [u8; 3],
    pub(crate) view: TimelineView,
    pub(crate) project_path: Option<PathBuf>,
    saved: SavedState,
    last_autosave: Instant,
    /// Project media that couldn't be found when it was opened.
    pub(crate) missing: Vec<PathBuf>,
    loading: Option<Receiver<Result<project::Loaded, String>>>,
    /// Unsaved work found from a previous session, waiting for an answer.
    pub(crate) recovery: Option<ProjectFile>,
    /// Snapshot taken when an inspector or preview edit starts, for undo.
    pub(crate) edit_snapshot: Option<Timeline>,
    recovery_applied: bool,
    edit_touched: Instant,
    pub(crate) player: Player,
    pub(crate) texture: Option<TextureHandle>,
    pub(crate) export: ExportDialog,
    pub(crate) shortcuts: crate::shortcuts::Shortcuts,
    pub(crate) shortcuts_open: bool,
    /// Waiting for a key press to give to this action.
    pub(crate) capture: Option<crate::shortcuts::Action>,
    pub(crate) capture_note: Option<String>,
    pub(crate) timeline_was_empty: bool,
}

impl CutlineApp {
    pub fn new(cc: &eframe::CreationContext<'_>, open: Vec<PathBuf>) -> Self {
        crate::text::warm_up();
        let (import_tx, import_rx) = channel();
        let update = match updater::spawn_check() {
            Some(rx) => UpdateState::Checking(rx),
            None => UpdateState::Disabled,
        };
        let mut app = Self {
            update,
            auto_add: open.clone(),
            media: Vec::new(),
            errors: Vec::new(),
            import_tx,
            import_rx,
            pending_imports: 0,
            ffmpeg_version: ffmpeg_version(),
            timeline: Timeline::default(),
            history: History::default(),
            copied: Copied::default(),
            canvas: None,
            background: [0, 0, 0],
            view: TimelineView::default(),
            project_path: None,
            saved: (Timeline::default(), None, [0, 0, 0]),
            last_autosave: Instant::now(),
            missing: Vec::new(),
            loading: None,
            recovery: project::autosave_path()
                .filter(|p| p.exists())
                .and_then(|p| ProjectFile::read(&p).ok())
                .filter(|f| !f.timeline.is_empty()),
            edit_snapshot: None,
            recovery_applied: false,
            edit_touched: Instant::now(),
            player: Player::new(cc.egui_ctx.clone()),
            thumbs: crate::thumbs::Thumbnails::new(cc.egui_ctx.clone()),
            proxies: crate::proxy::Proxies::new(cc.egui_ctx.clone()),
            quality: crate::player::Quality::load(),
            preview_px: (1280, 720),
            bin_selected: Vec::new(),
            bin_marquee: None,
            crop_mode: None,
            texture: None,
            export: ExportDialog::new(),
            shortcuts: crate::shortcuts::Shortcuts::load(),
            shortcuts_open: false,
            capture: None,
            capture_note: None,
            timeline_was_empty: true,
        };
        crate::theme::apply(&cc.egui_ctx);
        app.import(open, &cc.egui_ctx);
        app
    }

    /// Probes files on background threads so the UI never blocks.
    pub(crate) fn import(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        for path in paths {
            if path.is_dir() {
                let mut children: Vec<PathBuf> = std::fs::read_dir(&path)
                    .map(|d| {
                        d.flatten()
                            .map(|e| e.path())
                            .filter(|p| p.is_file())
                            .collect()
                    })
                    .unwrap_or_default();
                children.sort();
                self.import(children, ctx);
                continue;
            }
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(project::EXTENSION))
            {
                self.auto_add.retain(|p| *p != path);
                self.open_project_path(path, ctx);
                continue;
            }
            if self.media.iter().any(|m| m.path == path) {
                continue;
            }
            self.pending_imports += 1;
            let tx = self.import_tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = probe::probe(&path);
                let _ = tx.send(ImportResult { path, result });
                ctx.request_repaint();
            });
        }
    }

    fn poll_background(&mut self) {
        while let Ok(done) = self.import_rx.try_recv() {
            self.pending_imports -= 1;
            match done.result {
                Ok(info) => {
                    let info = Arc::new(info);
                    self.media.push(info.clone());
                    if let Some(pos) = self.auto_add.iter().position(|p| *p == info.path) {
                        self.auto_add.remove(pos);
                        self.add_to_timeline(info);
                    }
                }
                Err(e) => {
                    let name = done.path.file_name().unwrap_or_default().to_string_lossy();
                    self.errors.push(format!("{name}: {e}"));
                }
            }
        }
        if let Some(rx) = &self.loading {
            if let Ok(result) = rx.try_recv() {
                self.loading = None;
                match result {
                    Ok(loaded) => self.apply_loaded(loaded),
                    Err(e) => self.errors.push(e),
                }
            }
        }
        if let UpdateState::Checking(rx) = &self.update {
            if let Ok(result) = rx.try_recv() {
                self.update = match result {
                    CheckResult::UpToDate => UpdateState::UpToDate,
                    // Updates install straight away, no questions asked.
                    CheckResult::Available(r) => {
                        let version = r.version.to_string();
                        let (progress, result) = updater::start_install(r);
                        UpdateState::Installing {
                            version,
                            progress,
                            result,
                        }
                    }
                    CheckResult::Failed(e) => UpdateState::Failed(e),
                };
            }
        }
    }

    pub(crate) fn fps(&self) -> f64 {
        self.canvas.map_or(30.0, |c| c.fps)
    }

    /// Sets the canvas from the first video on the timeline, if not set yet.
    /// Text clips are canvas-sized layers; keep them in step with the canvas.
    fn fit_text_to_canvas(&mut self) {
        let size = self.canvas.map_or((1920, 1080), |c| c.size());
        let stale = |c: &crate::model::Clip| {
            c.is_text()
                && c.media
                    .video
                    .as_ref()
                    .is_none_or(|v| (v.width, v.height) != size)
        };
        if self.timeline.all_clips().any(stale) {
            let media = crate::model::text_media(size);
            for c in self.timeline.all_clips_mut() {
                if stale(c) {
                    c.media = media.clone();
                }
            }
            self.sync_scene();
        }
    }

    /// Adds a text clip at the playhead on the lowest free overlay track.
    pub(crate) fn add_text(&mut self) {
        self.history.record(&self.timeline);
        let size = self.canvas.map_or((1920, 1080), |c| c.size());
        let style = crate::model::TextStyle {
            font: crate::text::default_family(),
            ..Default::default()
        };
        let mut clip = crate::model::Clip::new_text(size, style);
        clip.start = self.player.time();
        let id = clip.id;
        self.timeline.place_clip(clip, TrackKind::Video, 1);
        self.view.select(Some(id));
        self.sync_scene();
    }

    /// Marks the moment at the playhead and opens its note for typing.
    pub(crate) fn add_marker(&mut self) {
        if self.timeline.is_empty() {
            return;
        }
        self.commit_edit();
        let before = self.timeline.clone();
        let t = self.player.time().min(self.timeline.duration());
        let (id, new) = self.timeline.add_marker(t, 0.5 / self.fps());
        if new {
            self.history.record(&before);
        }
        self.view.edit_marker(id);
    }

    fn ensure_canvas(&mut self) {
        if self.canvas.is_some() {
            return;
        }
        let Some(media) = self
            .timeline
            .all_clips()
            .filter(|c| !c.is_text())
            .map(|c| c.media.clone())
            .find(|m| m.video.is_some())
        else {
            return;
        };
        let v = media.video.as_ref().unwrap();
        let (w, h) = (v.width.max(2) & !1, v.height.max(2) & !1);
        let fps = if media.is_image() || v.fps <= 0.0 {
            30.0
        } else {
            v.fps
        };
        let canvas = Canvas {
            width: w,
            height: h,
            fps,
        };
        self.canvas = Some(canvas);
        self.export.choice.video_mbps = export::suggested_kbps((w, h), fps) as f32 / 1000.0;
    }

    pub(crate) fn add_to_timeline(&mut self, media: Arc<MediaInfo>) {
        self.history.record(&self.timeline);
        let id = self.timeline.append(media);
        self.view.select(Some(id));
        self.ensure_canvas();
    }

    pub(crate) fn selected(&self) -> Option<ClipRef> {
        crate::timeline::selected_ref(&self.view, &self.timeline)
    }

    pub(crate) fn locked_track(&self, r: ClipRef) -> bool {
        self.timeline
            .tracks(r.kind)
            .get(r.track)
            .is_some_and(|t| t.locked)
    }

    /// The clip an action without a clicked target applies to: the selected
    /// clip, else whatever is on the main track at the playhead.
    fn target_at(&self, t: f64) -> Option<ClipRef> {
        let main = || {
            self.timeline.video[0].clip_at(t).map(|clip| ClipRef {
                kind: TrackKind::Video,
                track: 0,
                clip,
            })
        };
        self.selected()
            .filter(|r| self.timeline.get(*r).is_some_and(|c| c.contains(t)))
            .or_else(main)
    }

    pub(crate) fn split(&mut self) {
        let t = self.player.time();
        if let Some(r) = self.target_at(t).filter(|r| !self.locked_track(*r)) {
            let before = self.timeline.clone();
            if self.timeline.split(r, t, 1.0 / self.fps()) {
                self.history.record(&before);
            }
        }
    }

    /// Copies the selected clips, or the one under the playhead. Returns
    /// their ids.
    pub(crate) fn copy_selected(&mut self, ctx: &egui::Context) -> Vec<u64> {
        let mut ids = self.view.all_selected();
        if ids.is_empty() {
            let r = self.target_at(self.player.time());
            ids.extend(r.and_then(|r| self.timeline.get(r)).map(|c| c.id));
        }
        let copied = self.timeline.copy(&ids);
        if !copied.is_empty() {
            self.copied = copied;
            // Ctrl+V only reaches the app when the system clipboard has
            // something on it.
            ctx.copy_text("Cutline clip".into());
        }
        ids
    }

    pub(crate) fn cut_selected(&mut self, ctx: &egui::Context) {
        self.commit_edit();
        let ids = self.copy_selected(ctx);
        self.delete_clips(ids);
    }

    pub(crate) fn paste(&mut self) {
        if self.copied.is_empty() {
            return;
        }
        self.commit_edit();
        self.history.record(&self.timeline);
        let ids = self
            .timeline
            .paste(&self.copied, self.player.time(), 1.0 / self.fps());
        self.view.select(ids.first().copied());
        self.view.group = ids.into_iter().skip(1).collect();
        self.ensure_canvas();
        self.sync_scene();
    }

    pub(crate) fn delete_selected(&mut self) {
        let mut ids = self.view.all_selected();
        if ids.is_empty() {
            let r = self.target_at(self.player.time());
            ids.extend(r.and_then(|r| self.timeline.get(r)).map(|c| c.id));
        }
        self.delete_clips(ids);
    }

    fn delete_clips(&mut self, ids: Vec<u64>) {
        let before = self.timeline.clone();
        for id in ids {
            if let Some(r) = self.timeline.find(id).filter(|r| !self.locked_track(*r)) {
                self.timeline.remove(r);
            }
        }
        if before != self.timeline {
            self.history.record(&before);
        }
        self.view.select(None);
    }

    pub(crate) fn detach_audio(&mut self, r: ClipRef) {
        let before = self.timeline.clone();
        if let Some(id) = self.timeline.detach_audio(r) {
            self.history.record(&before);
            self.view.select(Some(id));
        }
    }

    fn run_action(&mut self, ctx: &egui::Context, action: ClipAction, id: u64) {
        let Some(r) = self.timeline.find(id) else {
            return;
        };
        if self.locked_track(r) {
            return;
        }
        match action {
            ClipAction::Split => {
                let before = self.timeline.clone();
                if self.timeline.split(r, self.player.time(), 1.0 / self.fps()) {
                    self.history.record(&before);
                }
            }
            // The right-clicked clip is always part of the selection.
            ClipAction::Cut => self.cut_selected(ctx),
            ClipAction::Copy => {
                self.copy_selected(ctx);
            }
            ClipAction::Delete => {
                self.history.record(&self.timeline);
                self.timeline.remove(r);
                self.view.select(None);
            }
            ClipAction::DetachAudio => self.detach_audio(r),
            ClipAction::Crop => {
                self.player.pause();
                // Show a frame of the clip being cropped.
                if let Some(c) = self.timeline.get(r) {
                    if !c.contains(self.player.time()) {
                        let t = c.start + c.duration().min(1.0) / 2.0;
                        self.sync_scene();
                        self.player.seek(t);
                    }
                }
                self.view.select(Some(id));
                self.crop_mode = Some(id);
            }
            ClipAction::ToggleAudio => {
                self.history.record(&self.timeline);
                if let Some(c) = self.timeline.get_mut(r) {
                    c.audio_muted = !c.audio_muted;
                }
            }
        }
    }

    pub(crate) fn handle_timeline_output(
        &mut self,
        ctx: &egui::Context,
        out: crate::timeline::Output,
    ) {
        if let Some((action, id)) = out.action {
            self.run_action(ctx, action, id);
        }
        if out.paste {
            self.paste();
        }
        self.ensure_canvas();
        self.player.set_scrubbing(out.scrubbing);
        if let Some(seek) = out.seek {
            self.sync_scene();
            self.player.seek(seek);
        }
    }

    /// Call after an inspector or preview edit with the timeline as it was
    /// before; the edit becomes one undo step when the gesture ends.
    pub(crate) fn track_edit(&mut self, before: Timeline) {
        if before != self.timeline {
            if self.edit_snapshot.is_none() {
                self.edit_snapshot = Some(before);
            }
            self.edit_touched = Instant::now();
        }
    }

    /// Turns a finished inspector/preview edit into an undo step.
    pub(crate) fn commit_edit(&mut self) {
        if let Some(before) = self.edit_snapshot.take() {
            if before != self.timeline {
                self.history.record(&before);
            }
        }
    }

    fn maybe_commit_edit(&mut self, ctx: &egui::Context) {
        if self.edit_snapshot.is_none() {
            return;
        }
        let busy = ctx.input(|i| i.pointer.any_down()) || ctx.egui_wants_keyboard_input();
        // Scroll-wheel resizing has no "release", so wait for a short pause.
        if !busy && self.edit_touched.elapsed().as_secs_f32() > 0.4 {
            self.commit_edit();
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
    }

    pub(crate) fn scene(&self) -> Scene {
        let mut timeline = self.timeline.clone();
        // Typing a note must not make the player redraw or restart sound.
        timeline.markers.clear();
        // While cropping, show the whole frame so the crop box can grow back out.
        if let Some(c) = self
            .crop_mode
            .and_then(|id| timeline.find(id))
            .and_then(|r| timeline.get_mut(r))
        {
            c.transform.crop = [0.0; 4];
        }
        Scene {
            timeline,
            proxies: if self.quality.uses_proxies() {
                self.proxies.active()
            } else {
                Default::default()
            },
            canvas: self.canvas.map_or((1920, 1080), |c| c.size()),
            background: self.background,
        }
    }

    pub(crate) fn sync_scene(&mut self) {
        let scene = self.scene();
        self.player.set_scene(scene);
    }

    // ---- Projects -------------------------------------------------------

    fn state(&self) -> SavedState {
        (self.timeline.clone(), self.canvas, self.background)
    }

    pub(crate) fn dirty(&self) -> bool {
        self.saved.0 != self.timeline
            || self.saved.1 != self.canvas
            || self.saved.2 != self.background
    }

    pub(crate) fn project_title(&self) -> String {
        let name = project::display_name(self.project_path.as_deref());
        if self.dirty() && !self.timeline.is_empty() {
            format!("{name} •")
        } else {
            name
        }
    }

    fn project_file(&self) -> ProjectFile {
        ProjectFile::new(self.canvas, self.background, &self.media, &self.timeline)
    }

    pub(crate) fn save(&mut self, save_as: bool) {
        let path = match (&self.project_path, save_as) {
            (Some(p), false) => p.clone(),
            _ => {
                let name = format!(
                    "{}.{}",
                    project::display_name(self.project_path.as_deref()),
                    project::EXTENSION
                );
                let mut dialog = rfd::FileDialog::new()
                    .add_filter("Cutline project", &[project::EXTENSION])
                    .set_file_name(name);
                if let Some(dir) = self
                    .timeline
                    .all_clips()
                    .next()
                    .and_then(|c| c.path.parent())
                {
                    dialog = dialog.set_directory(dir);
                }
                let Some(mut p) = dialog.save_file() else {
                    return;
                };
                if p.extension().is_none() {
                    p.set_extension(project::EXTENSION);
                }
                p
            }
        };
        match self.project_file().save(&path) {
            Ok(()) => {
                self.project_path = Some(path);
                self.saved = self.state();
                self.remove_autosave();
            }
            Err(e) => self.errors.push(e),
        }
    }

    pub(crate) fn open_project_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Cutline project", &[project::EXTENSION])
            .pick_file()
        {
            self.open_project_path(path, ctx);
        }
    }

    /// Reads a project and probes its media in the background.
    pub(crate) fn open_project_path(&mut self, path: PathBuf, ctx: &egui::Context) {
        match ProjectFile::read(&path) {
            Ok(mut file) => {
                file.origin = Some(path);
                self.open_project_file(file, ctx);
            }
            Err(e) => self.errors.push(e),
        }
    }

    pub(crate) fn open_project_file(&mut self, file: ProjectFile, ctx: &egui::Context) {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Ok(project::load(file)));
            ctx.request_repaint();
        });
        self.loading = Some(rx);
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    fn apply_loaded(&mut self, loaded: project::Loaded) {
        let project::Loaded {
            file,
            media,
            missing,
        } = loaded;
        let recovered = self.recovery_applied;
        self.player.pause();
        self.timeline = file.timeline;
        self.timeline.normalize();
        self.canvas = file.canvas;
        self.background = file.background;
        self.media = media;
        self.missing = missing;
        self.history.clear();
        self.copied = Copied::default();
        self.view = TimelineView::default();
        self.project_path = file.origin;
        self.saved = self.state();
        if recovered {
            // Recovered work isn't on disk yet: keep it marked unsaved.
            self.saved.0 = Timeline::default();
        }
        self.recovery_applied = false;
        self.sync_scene();
        self.player.seek(0.0);
    }

    pub(crate) fn new_project(&mut self) {
        self.player.pause();
        self.timeline = Timeline::default();
        self.canvas = None;
        self.background = [0, 0, 0];
        self.media.clear();
        self.missing.clear();
        self.history.clear();
        self.copied = Copied::default();
        self.view = TimelineView::default();
        self.project_path = None;
        self.saved = self.state();
        self.remove_autosave();
    }

    /// Points at a folder and looks for the missing files there by name.
    pub(crate) fn relink_missing(&mut self) {
        let Some(dir) = rfd::FileDialog::new().pick_folder() else {
            return;
        };
        let mut loaded = project::Loaded {
            file: self.project_file(),
            media: self.media.clone(),
            missing: std::mem::take(&mut self.missing),
        };
        let found = project::relink(&mut loaded, &dir);
        self.missing = loaded.missing;
        if found > 0 {
            self.history.record(&self.timeline);
            self.timeline = loaded.file.timeline;
            // Copies still point at the old location.
            self.copied = Copied::default();
            self.media = loaded.media;
        }
    }

    pub(crate) fn recover(&mut self, ctx: &egui::Context, accept: bool) {
        if let Some(file) = self.recovery.take() {
            if accept {
                self.recovery_applied = true;
                self.open_project_file(file, ctx);
            } else {
                self.remove_autosave();
            }
        }
    }

    fn autosave(&mut self, force: bool) {
        if self.recovery.is_some() || self.loading.is_some() {
            return; // never overwrite work that hasn't been recovered yet
        }
        if !force && self.last_autosave.elapsed() < AUTOSAVE_EVERY {
            return;
        }
        self.last_autosave = Instant::now();
        if !self.dirty() || self.timeline.is_empty() {
            return;
        }
        if let Some(path) = project::autosave_path() {
            let mut file = self.project_file();
            file.origin = self.project_path.clone();
            let _ = file.save(&path);
        }
    }

    fn remove_autosave(&self) {
        if let Some(path) = project::autosave_path() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// On close: unsaved work stays in the autosave and is offered next
    /// launch; a clean project leaves nothing behind.
    fn on_close(&mut self) {
        // Exports and proxies stop with the app instead of running on unseen.
        export::kill_all();
        if self.dirty() && !self.timeline.is_empty() {
            self.autosave(true);
        } else if self.recovery.is_none() {
            self.remove_autosave();
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let frame = 1.0 / self.fps();
        let t = self.player.time();
        if self.capture.is_some() {
            return; // the shortcuts window is listening for a new key
        }
        if self.crop_mode.is_some()
            && ctx.input_mut(|i| {
                i.consume_key(Modifiers::NONE, Key::Enter)
                    || i.consume_key(Modifiers::NONE, Key::Escape)
            })
        {
            self.crop_mode = None;
        }
        if ctx.input(|i| i.modifiers.command) {
            self.commit_edit();
        }
        use crate::shortcuts::Action as A;
        for action in self.shortcuts.pressed(ctx) {
            match action {
                A::PlayPause => self.player.toggle(),
                A::Play => self.player.play(),
                A::Back5 => self.player.seek(t - 5.0),
                A::FrameBack => self.player.seek(t - frame),
                A::FrameForward => self.player.seek(t + frame),
                A::SecondBack => self.player.seek(t - 1.0),
                A::SecondForward => self.player.seek(t + 1.0),
                A::ToStart => self.player.seek(0.0),
                A::ToEnd => self.player.seek(self.timeline.duration()),
                A::Split => self.split(),
                A::Delete => self.delete_selected(),
                A::Cut => self.cut_selected(ctx),
                A::Copy => {
                    self.copy_selected(ctx);
                }
                A::Paste => self.paste(),
                A::Detach => {
                    if let Some(r) = self.selected().filter(|r| !self.locked_track(*r)) {
                        self.detach_audio(r);
                    }
                }
                A::AddText => self.add_text(),
                A::AddMarker => {
                    self.add_marker();
                    // The key's own letter must not land in the note.
                    ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_))));
                }
                A::MarkIn => {
                    self.view.mark_in = Some(t);
                    if self.view.mark_out.is_some_and(|o| o <= t) {
                        self.view.mark_out = None;
                    }
                }
                A::MarkOut => {
                    self.view.mark_out = Some(t);
                    if self.view.mark_in.is_some_and(|i| i >= t) {
                        self.view.mark_in = None;
                    }
                }
                A::ClearMarks => {
                    self.view.mark_in = None;
                    self.view.mark_out = None;
                }
                A::Undo => {
                    self.history.undo(&mut self.timeline);
                }
                A::Redo => {
                    self.history.redo(&mut self.timeline);
                }
                A::Save => self.save(false),
                A::SaveAs => self.save(true),
                A::Open => self.open_project_dialog(ctx),
                A::Export => {
                    if !self.timeline.is_empty() {
                        self.export.open = true;
                    }
                }
            }
        }
    }

    /// Lists every shortcut and lets the user give an action a new key.
    fn shortcuts_window(&mut self, ctx: &egui::Context) {
        if !self.shortcuts_open {
            self.capture = None;
            return;
        }
        use crate::shortcuts::{Action, Combo};
        // Listening for a key: take the first press (Esc cancels).
        if let Some(action) = self.capture {
            let pressed = ctx.input_mut(|i| {
                crate::shortcuts::clipboard_to_keys(&mut i.events);
                i.events.iter().find_map(|e| match e {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => Some((*key, *modifiers)),
                    _ => None,
                })
            });
            if let Some((key, mods)) = pressed {
                ctx.input_mut(|i| i.consume_key(mods, key));
                self.capture = None;
                if key == Key::Escape && mods.is_none() {
                    self.capture_note = None;
                } else {
                    let combo = Combo::from_event(key, mods);
                    self.capture_note = self.shortcuts.assign(action, combo).map(|old| {
                        format!("{} was taken from \"{}\".", combo.display(), old.label())
                    });
                    self.shortcuts.save();
                }
            }
        }
        let mut open = self.shortcuts_open;
        egui::Window::new("Keyboard shortcuts")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("Click a shortcut, then press the new key. Esc cancels.")
                        .size(12.0)
                        .weak(),
                );
                if let Some(note) = &self.capture_note {
                    ui.colored_label(crate::theme::accent(), note);
                }
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(ctx.content_rect().height() * 0.6)
                    .show(ui, |ui| {
                        egui::Grid::new("shortcuts_grid")
                            .num_columns(2)
                            .spacing([24.0, 6.0])
                            .show(ui, |ui| {
                                for a in Action::ALL {
                                    ui.label(a.label());
                                    let listening = self.capture == Some(a);
                                    let text = if listening {
                                        "Press a key…".to_string()
                                    } else {
                                        let t = self.shortcuts.text(a);
                                        if t.is_empty() {
                                            "None".into()
                                        } else {
                                            t
                                        }
                                    };
                                    let btn = egui::Button::new(
                                        RichText::new(text).monospace().size(12.0),
                                    )
                                    .selected(listening)
                                    .min_size(egui::vec2(150.0, 0.0));
                                    if ui.add(btn).clicked() {
                                        self.capture = if listening { None } else { Some(a) };
                                        self.capture_note = None;
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                ui.add_space(8.0);
                if crate::theme::hold_button(ui, "Hold to reset all", crate::theme::danger())
                    .changed()
                {
                    self.shortcuts = Default::default();
                    self.shortcuts.save();
                    self.capture = None;
                    self.capture_note = Some("All shortcuts are back to their defaults.".into());
                }
            });
        self.shortcuts_open = open;
    }

    /// Asks whether to restore unsaved work from the last session.
    fn recovery_window(&mut self, ctx: &egui::Context) {
        if self.is_loading() {
            egui::Window::new("Opening project")
                .title_bar(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Opening project…");
                    });
                });
            return;
        }
        let Some(file) = &self.recovery else {
            return;
        };
        let name = project::display_name(file.origin.as_deref());
        let clips = file.timeline.clip_count();
        let length = probe::format_duration(file.timeline.duration());
        let mut answer = None;
        egui::Window::new("Restore unsaved work?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(340.0);
                ui.label(format!(
                    "Cutline closed with unsaved changes to \"{name}\" ({clips} clips, {length})."
                ));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if layout::primary_button(ui, "Restore", true).clicked() {
                        answer = Some(true);
                    }
                    ui.add_space(6.0);
                    if theme::hold_button(ui, "Hold to discard", theme::danger()).changed() {
                        answer = Some(false);
                    }
                });
            });
        if let Some(accept) = answer {
            self.recover(ctx, accept);
        }
    }

    /// Full-window overlay while an update downloads. Blocks editing: the app
    /// restarts into the new version as soon as it finishes.
    fn update_overlay(&mut self, ctx: &egui::Context) {
        let UpdateState::Installing {
            version,
            progress,
            result,
        } = &self.update
        else {
            return;
        };
        if let Ok(err) = result.try_recv() {
            self.update =
                UpdateState::Failed(format!("couldn't update ({err}), will retry next launch"));
            return;
        }
        let p = progress.lock().unwrap().clone();
        let version = version.clone();
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("update_overlay"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
                ui.painter()
                    .rect_filled(rect, 0.0, theme::bg(5).gamma_multiply(0.94));
                let card = egui::Rect::from_center_size(rect.center(), egui::vec2(420.0, 150.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(card), |ui| {
                    egui::Frame::window(ui.style())
                        .inner_margin(20.0)
                        .show(ui, |ui| {
                            ui.set_width(380.0);
                            ui.label(
                                RichText::new(format!("Updating Cutline to {version}"))
                                    .size(18.0)
                                    .strong(),
                            );
                            ui.add_space(10.0);
                            let full = ui.available_width();
                            theme::progress_button(ui, "Update", Some(p.fraction()), full);
                            ui.add_space(6.0);
                            let detail = match p.stage {
                                "Downloading" => {
                                    let eta = p
                                        .eta_seconds()
                                        .map(|s| format!(" · about {} left", human_secs(s)))
                                        .unwrap_or_default();
                                    format!("{} of {}{eta}", mb(p.done as f64), mb(p.total as f64))
                                }
                                other => format!("{other}…"),
                            };
                            ui.weak(detail);
                        });
                });
            });
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }

    pub(crate) fn upload_preview_frame(&mut self, ctx: &egui::Context) {
        let frame = self.player.frame.lock().unwrap().take();
        if let Some(frame) = frame {
            // The canvas is always opaque, so there is no alpha to multiply.
            let image = egui::ColorImage::from_rgba_premultiplied(
                [frame.image.width, frame.image.height],
                &frame.image.pixels,
            );
            match &mut self.texture {
                Some(t) => t.set(image, TextureOptions::LINEAR),
                None => {
                    self.texture = Some(ctx.load_texture("preview", image, TextureOptions::LINEAR))
                }
            }
        }
        if self.timeline.is_empty() {
            self.texture = None;
        }
    }
}

impl eframe::App for CutlineApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.poll_background();
        self.thumbs.poll(ctx);
        self.proxies.poll();
        self.fit_text_to_canvas();
        self.handle_drops(ctx);
        // A new press starts a new gesture: finish any pending edit first.
        if ctx.input(|i| i.pointer.any_pressed()) {
            self.commit_edit();
        }
        self.handle_keys(ctx);
        if ctx.input(|i| i.viewport().close_requested()) {
            self.on_close();
        } else {
            self.autosave(false);
            ctx.request_repaint_after(AUTOSAVE_EVERY);
        }

        let g = layout::GAP;
        egui::Panel::top("top")
            .exact_size(52.0)
            .frame(layout::gap_frame(14.0, 14.0, 8.0, 4.0))
            .show(ui, |ui| self.top_bar(ui));

        // Every panel edge can be dragged; the preview takes what is left,
        // so making one area bigger makes its neighbours smaller.
        let screen_h = ctx.content_rect().height();
        let rows_h = crate::timeline::rows_height(&self.timeline);
        let timeline = egui::Panel::bottom("timeline")
            .resizable(true)
            .default_size((rows_h + 80.0).clamp(220.0, screen_h * 0.5))
            .size_range(150.0..=(screen_h * 0.8).max(160.0))
            .show_separator_line(false)
            .frame(layout::gap_frame(g, g, 0.0, g))
            .show(ui, |ui| layout::card(ui, |ui| self.timeline_panel(ui)))
            .response
            .rect;

        let bin = egui::Panel::left("bin")
            .default_size(320.0)
            .size_range(160.0..=900.0)
            .resizable(true)
            .show_separator_line(false)
            .frame(layout::gap_frame(g, 0.0, g, g))
            .show(ui, |ui| layout::card(ui, |ui| self.media_bin(ui)))
            .response
            .rect;

        let inspector = egui::Panel::right("inspector")
            .default_size(260.0)
            .size_range(200.0..=700.0)
            .resizable(true)
            .show_separator_line(false)
            .frame(layout::gap_frame(0.0, g, g, g))
            .show(ui, |ui| layout::card(ui, |ui| self.inspector(ui)))
            .response
            .rect;

        egui::CentralPanel::default()
            .frame(layout::gap_frame(g, g, g, g))
            .show(ui, |ui| layout::card(ui, |ui| self.preview(ui)));
        layout::paint_grips(ctx, timeline, bin, inspector);

        self.maybe_commit_edit(ctx);
        self.sync_scene();
        self.view.prune(&self.timeline);
        self.view.can_paste = !self.copied.is_empty();
        if self.crop_mode.is_some() && self.crop_mode != self.view.selected {
            self.crop_mode = None;
        }
        self.recovery_window(ctx);
        self.export_window(ctx);
        self.shortcuts_window(ctx);
        self.update_overlay(ctx);
        if self.player.clock.playing() {
            ctx.request_repaint();
        }
    }
}

pub(crate) fn human_secs(s: f64) -> String {
    if s < 60.0 {
        format!("{:.0} s", s.max(1.0))
    } else {
        format!("{:.0} min {:.0} s", (s / 60.0).floor(), s % 60.0)
    }
}

pub(crate) fn mb(bytes: f64) -> String {
    if bytes >= 1e9 {
        format!("{:.2} GB", bytes / 1e9)
    } else {
        format!("{:.1} MB", bytes / 1e6)
    }
}

/// Opens the folder containing `path` with the file selected.
pub(crate) fn reveal(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer")
            .arg("/select,")
            .arg(path)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

fn ffmpeg_version() -> String {
    // SAFETY: av_version_info returns a static NUL-terminated string.
    let v = unsafe { std::ffi::CStr::from_ptr(ffmpeg_next::ffi::av_version_info()) };
    format!("FFmpeg {}", v.to_string_lossy())
}
