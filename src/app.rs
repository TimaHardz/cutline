use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

use egui::{Color32, Key, Modifiers, RichText, TextureHandle, TextureOptions};

use crate::export::{self, Encoder, ExportJob, Progress, Settings, SizeMode};
use crate::layout;
use crate::model::{ClipRef, History, Timeline, TrackKind};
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

const RESOLUTIONS: [u32; 6] = [360, 480, 720, 1080, 1440, 2160];
const FRAME_RATES: [f64; 9] = [0.0, 23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0];
const AUDIO_KBPS: [u32; 6] = [64, 96, 128, 192, 256, 320];

pub(crate) struct ExportDialog {
    pub(crate) open: bool,
    height: u32,
    /// 0.0 = same as source.
    fps: f64,
    encoder: Encoder,
    use_target: bool,
    video_mbps: f32,
    target_mb: f64,
    two_pass: bool,
    audio_kbps: u32,
    encoders: Option<Vec<Encoder>>,
    encoders_rx: Option<Receiver<Vec<Encoder>>>,
    job: Option<RunningExport>,
    last: Option<String>,
}

pub(crate) struct RunningExport {
    job: ExportJob,
    rx: Receiver<Progress>,
    started: Instant,
    fraction: f64,
    pass: u8,
    predicted: f64,
}

pub struct CutlineApp {
    pub(crate) update: UpdateState,
    pub(crate) thumbs: crate::thumbs::Thumbnails,
    /// Media bin selection (paths, in click order).
    pub(crate) bin_selected: Vec<PathBuf>,
    /// Rubber-band selection in the media bin: start point and what was selected before.
    pub(crate) bin_marquee: Option<(egui::Pos2, Vec<PathBuf>)>,
    /// Clip whose crop is being edited in the preview.
    pub(crate) crop_mode: Option<u64>,
    pub(crate) logo: Option<TextureHandle>,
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
}

impl CutlineApp {
    pub fn new(cc: &eframe::CreationContext<'_>, open: Vec<PathBuf>) -> Self {
        let (import_tx, import_rx) = channel();
        let update = match updater::spawn_check() {
            Some(rx) => UpdateState::Checking(rx),
            None => UpdateState::Disabled,
        };
        // Probe GPU encoders in the background: a test encode takes a moment.
        let (enc_tx, enc_rx) = channel();
        std::thread::spawn(move || {
            let _ = enc_tx.send(export::available_encoders());
        });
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
            bin_selected: Vec::new(),
            bin_marquee: None,
            crop_mode: None,
            logo: None,
            texture: None,
            export: ExportDialog {
                open: false,
                height: 1080,
                fps: 0.0,
                encoder: Encoder::X264,
                use_target: false,
                video_mbps: 8.0,
                target_mb: 10.0,
                two_pass: true,
                audio_kbps: 192,
                encoders: None,
                encoders_rx: Some(enc_rx),
                job: None,
                last: None,
            },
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
        if let Some(rx) = &self.export.encoders_rx {
            if let Ok(list) = rx.try_recv() {
                // Default to the GPU encoder when there is one: it's much faster.
                if list.contains(&Encoder::AmfH264) {
                    self.export.encoder = Encoder::AmfH264;
                }
                self.export.encoders = Some(list);
                self.export.encoders_rx = None;
            }
        }
    }

    pub(crate) fn fps(&self) -> f64 {
        self.canvas.map_or(30.0, |c| c.fps)
    }

    /// Sets the canvas from the first video on the timeline, if not set yet.
    fn ensure_canvas(&mut self) {
        if self.canvas.is_some() {
            return;
        }
        let Some(media) = self
            .timeline
            .all_clips()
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
        self.export.height = canvas.short_side().min(2160);
        self.export.video_mbps = export::suggested_kbps((w, h), fps) as f32 / 1000.0;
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

    pub(crate) fn delete_selected(&mut self) {
        let mut ids = self.view.all_selected();
        if ids.is_empty() {
            let r = self.target_at(self.player.time());
            ids.extend(r.and_then(|r| self.timeline.get(r)).map(|c| c.id));
        }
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

    fn run_action(&mut self, action: ClipAction, id: u64) {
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

    pub(crate) fn handle_timeline_output(&mut self, out: crate::timeline::Output) {
        if let Some((action, id)) = out.action {
            self.run_action(action, id);
        }
        self.ensure_canvas();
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
        self.view = TimelineView::default();
        self.project_path = file.origin;
        self.saved = self.state();
        if recovered {
            // Recovered work isn't on disk yet: keep it marked unsaved.
            self.saved.0 = Timeline::default();
        }
        self.recovery_applied = false;
        if let Some(c) = self.canvas {
            self.export.height = c.short_side().min(2160);
        }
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
        let key = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        let none = Modifiers::NONE;

        if key(none, Key::Space) || key(none, Key::K) {
            self.player.toggle();
        }
        if key(none, Key::L) {
            self.player.play();
        }
        if key(none, Key::J) {
            self.player.seek(t - 5.0);
        }
        if self.crop_mode.is_some() && (key(none, Key::Enter) || key(none, Key::Escape)) {
            self.crop_mode = None;
        }
        if key(none, Key::S) {
            self.split();
        }
        if key(none, Key::Delete) || key(none, Key::Backspace) {
            self.delete_selected();
        }
        if key(none, Key::ArrowLeft) {
            self.player.seek(t - frame);
        }
        if key(none, Key::ArrowRight) {
            self.player.seek(t + frame);
        }
        if key(Modifiers::SHIFT, Key::ArrowLeft) {
            self.player.seek(t - 1.0);
        }
        if key(Modifiers::SHIFT, Key::ArrowRight) {
            self.player.seek(t + 1.0);
        }
        if key(none, Key::Home) {
            self.player.seek(0.0);
        }
        if key(none, Key::End) {
            self.player.seek(self.timeline.duration());
        }
        if ctx.input(|i| i.modifiers.command) {
            self.commit_edit();
        }
        if key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || key(Modifiers::COMMAND, Key::Y) {
            self.history.redo(&mut self.timeline);
        } else if key(Modifiers::COMMAND, Key::Z) {
            self.history.undo(&mut self.timeline);
        }
        if key(Modifiers::COMMAND, Key::E) && !self.timeline.is_empty() {
            self.export.open = true;
        }
        if key(Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
            self.save(true);
        } else if key(Modifiers::COMMAND, Key::S) {
            self.save(false);
        }
        if key(Modifiers::COMMAND, Key::O) {
            self.open_project_dialog(ctx);
        }
        if key(Modifiers::COMMAND, Key::D) {
            if let Some(r) = self.selected().filter(|r| !self.locked_track(*r)) {
                self.detach_audio(r);
            }
        }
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
        if let Some(frame) = self.player.frame.lock().unwrap().take() {
            let image = egui::ColorImage::from_rgba_unmultiplied(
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

    fn poll_export(&mut self) {
        let Some(run) = &mut self.export.job else {
            return;
        };
        let mut finished = None;
        while let Ok(p) = run.rx.try_recv() {
            match p {
                Progress::Running { fraction, pass } => {
                    run.fraction = fraction;
                    run.pass = pass;
                }
                Progress::Done { path, bytes } => {
                    let diff = (bytes as f64 - run.predicted) / run.predicted.max(1.0) * 100.0;
                    finished = Some(format!(
                        "Saved {} in {:.0} s.\nActual size {}, predicted {} ({diff:+.1}%).",
                        path.display(),
                        run.started.elapsed().as_secs_f64(),
                        mb(bytes as f64),
                        mb(run.predicted),
                    ));
                    reveal(&path);
                }
                Progress::Failed(e) => finished = Some(format!("Export failed. {e}")),
                Progress::Cancelled => finished = Some("Export cancelled.".into()),
            }
        }
        if let Some(msg) = finished {
            self.export.last = Some(msg);
            self.export.job = None;
        }
    }

    fn export_window(&mut self, ctx: &egui::Context) {
        self.poll_export();
        if !self.export.open {
            return;
        }
        let canvas = self.canvas.unwrap_or(Canvas {
            width: 1920,
            height: 1080,
            fps: 30.0,
        });
        let duration = self.timeline.duration();
        let mut open = self.export.open;
        let mut start = false;
        let mut cancel = false;
        egui::Window::new("Export MP4")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
            let d = &mut self.export;
            let busy = d.job.is_some();
            ui.add_enabled_ui(!busy, |ui| {
                egui::Grid::new("export").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Resolution");
                    egui::ComboBox::from_id_salt("res").selected_text(res_label(d.height, canvas)).show_ui(ui, |ui| {
                        for h in RESOLUTIONS {
                            ui.selectable_value(&mut d.height, h, res_label(h, canvas));
                        }
                    });
                    ui.end_row();

                    ui.label("Frame rate");
                    egui::ComboBox::from_id_salt("fps").selected_text(fps_label(d.fps, canvas.fps)).show_ui(ui, |ui| {
                        for f in FRAME_RATES {
                            ui.selectable_value(&mut d.fps, f, fps_label(f, canvas.fps));
                        }
                    });
                    ui.end_row();

                    ui.label("Encoder");
                    match &d.encoders {
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Checking GPU…");
                            });
                        }
                        Some(list) => {
                            egui::ComboBox::from_id_salt("enc").selected_text(d.encoder.label()).show_ui(ui, |ui| {
                                for e in list {
                                    ui.selectable_value(&mut d.encoder, *e, e.label());
                                }
                            });
                        }
                    }
                    ui.end_row();

                    ui.label("Size");
                    theme::tabs(ui, "size_mode", &mut d.use_target, &[(false, "Bitrate"), (true, "Target file size")]);
                    ui.end_row();

                    let out_size = export::output_size((canvas.width, canvas.height), d.height);
                    let out_fps = if d.fps > 0.0 { d.fps } else { canvas.fps };
                    if d.use_target {
                        ui.label("Target");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::DragValue::new(&mut d.target_mb).range(0.5..=50_000.0).speed(0.5).suffix(" MB"),
                            );
                            for (label, size) in [("Discord 10 MB", 10.0), ("25 MB", 25.0), ("50 MB", 50.0)] {
                                if ui.small_button(label).clicked() {
                                    d.target_mb = size;
                                }
                            }
                        });
                    } else {
                        ui.label("Video bitrate");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Slider::new(&mut d.video_mbps, 0.5..=100.0)
                                    .logarithmic(true)
                                    .suffix(" Mbps")
                                    .max_decimals(1),
                            );
                            let suggested = export::suggested_kbps(out_size, out_fps) as f32 / 1000.0;
                            if ui.small_button(format!("Suggested: {suggested}")).clicked() {
                                d.video_mbps = suggested;
                            }
                        });
                    }
                    ui.end_row();

                    ui.label("Audio");
                    egui::ComboBox::from_id_salt("abr").selected_text(format!("AAC {} kbps", d.audio_kbps)).show_ui(
                        ui,
                        |ui| {
                            for k in AUDIO_KBPS {
                                ui.selectable_value(&mut d.audio_kbps, k, format!("AAC {k} kbps"));
                            }
                        },
                    );
                    ui.end_row();

                    if d.encoder.supports_two_pass() {
                        ui.label("Passes");
                        ui.add(theme::toggle(&mut d.two_pass, "2-pass (accurate size, slower)"));
                        ui.end_row();
                    }
                });
            });

            ui.separator();
            let settings = d.settings(canvas.fps);
            let out_size = export::output_size((canvas.width, canvas.height), d.height);
            match settings.video_kbps(duration) {
                Some(v) => {
                    let bytes = export::estimate_bytes(v, d.audio_kbps as f64, duration);
                    let accuracy = if d.encoder.supports_two_pass() && !d.two_pass {
                        "1-pass can drift 5–10%"
                    } else {
                        "usually within 2–3%"
                    };
                    ui.label(RichText::new(format!("Estimated size: {}", mb(bytes))).strong().size(16.0));
                    ui.weak(format!(
                        "{}×{} · {:.1} Mbps video · {} long · {accuracy}",
                        out_size.0,
                        out_size.1,
                        v / 1000.0,
                        probe::format_duration(duration)
                    ));
                    let suggested = export::suggested_kbps(out_size, settings.fps) as f64;
                    if v < suggested * 0.35 {
                        ui.colored_label(
                            Color32::from_rgb(255, 190, 80),
                            "Low bitrate for this resolution. A lower resolution will look sharper.",
                        );
                    }
                }
                None => {
                    ui.colored_label(Color32::LIGHT_RED, "Target size is too small for this video's length.");
                }
            }

            ui.add_space(6.0);
            let progress = d.job.as_ref().map(|r| r.fraction as f32);
            let full = ui.available_width();
            if theme::progress_button(ui, "Export", progress, full).clicked()
                && settings.video_kbps(duration).is_some()
            {
                start = true;
            }
            if let Some(run) = &d.job {
                let elapsed = run.started.elapsed().as_secs_f64();
                let remaining = if run.fraction > 0.02 { elapsed / run.fraction - elapsed } else { f64::NAN };
                let pass = if settings.two_pass && settings.encoder.supports_two_pass() {
                    format!("Pass {} of 2 · ", run.pass)
                } else {
                    String::new()
                };
                ui.horizontal(|ui| {
                    let left = if remaining.is_finite() { format!(" · about {remaining:.0} s left") } else { String::new() };
                    ui.label(format!("{pass}{elapsed:.0} s elapsed{left}"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::hold_button(ui, "Hold to cancel", theme::danger()).changed() {
                            cancel = true;
                        }
                    });
                });
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
            if let Some(msg) = &d.last {
                ui.label(msg);
            }
        });
        self.export.open = open;

        if cancel {
            if let Some(run) = &self.export.job {
                run.job.cancel();
            }
        }
        if start {
            self.start_export(ctx, canvas, duration);
        }
    }

    fn start_export(&mut self, ctx: &egui::Context, canvas: Canvas, duration: f64) {
        let first = self.timeline.all_clips().next().map(|c| c.path.clone());
        let default_name = first
            .as_ref()
            .map(|p| {
                format!(
                    "{} edit.mp4",
                    p.file_stem().unwrap_or_default().to_string_lossy()
                )
            })
            .unwrap_or_else(|| "export.mp4".into());
        let mut dialog = rfd::FileDialog::new()
            .add_filter("MP4 video", &["mp4"])
            .set_file_name(default_name);
        if let Some(dir) = first.as_ref().and_then(|p| p.parent()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(mut path) = dialog.save_file() else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("mp4");
        }
        let settings = self.export.settings(canvas.fps);
        let predicted = settings.video_kbps(duration).map_or(0.0, |v| {
            export::estimate_bytes(v, settings.audio_kbps as f64, duration)
        });
        let (tx, rx) = channel();
        let job = export::start(
            export::Job {
                timeline: self.timeline.clone(),
                canvas: canvas.size(),
                background: self.background,
            },
            settings,
            path,
            tx,
            ctx.clone(),
        );
        self.export.last = None;
        self.export.job = Some(RunningExport {
            job,
            rx,
            started: Instant::now(),
            fraction: 0.0,
            pass: 1,
            predicted,
        });
    }
}

impl ExportDialog {
    fn settings(&self, source_fps: f64) -> Settings {
        Settings {
            height: self.height,
            fps: if self.fps > 0.0 { self.fps } else { source_fps },
            encoder: self.encoder,
            size: if self.use_target {
                SizeMode::TargetMb(self.target_mb)
            } else {
                SizeMode::Bitrate {
                    video_kbps: (self.video_mbps * 1000.0).round() as u32,
                }
            },
            two_pass: self.two_pass,
            audio_kbps: self.audio_kbps,
        }
    }
}

impl eframe::App for CutlineApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.poll_background();
        self.thumbs.poll(ctx);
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

        // The timeline grows with its tracks, up to about half the window.
        let rows_h = crate::timeline::rows_height(&self.timeline);
        let max_h = (ctx.content_rect().height() * 0.5).max(220.0);
        egui::Panel::bottom("timeline")
            .exact_size((rows_h + 80.0).clamp(200.0, max_h))
            .frame(layout::gap_frame(g, g, 0.0, g))
            .show(ui, |ui| layout::card(ui, |ui| self.timeline_panel(ui)));

        egui::Panel::left("bin")
            .default_size(320.0)
            .size_range(220.0..=600.0)
            .resizable(true)
            .show_separator_line(false)
            .frame(layout::gap_frame(g, 0.0, g, g))
            .show(ui, |ui| layout::card(ui, |ui| self.media_bin(ui)));

        egui::Panel::right("inspector")
            .default_size(260.0)
            .size_range(200.0..=420.0)
            .resizable(true)
            .show_separator_line(false)
            .frame(layout::gap_frame(0.0, g, g, g))
            .show(ui, |ui| layout::card(ui, |ui| self.inspector(ui)));

        egui::CentralPanel::default()
            .frame(layout::gap_frame(g, g, g, g))
            .show(ui, |ui| layout::card(ui, |ui| self.preview(ui)));

        self.maybe_commit_edit(ctx);
        self.sync_scene();
        self.view.prune(&self.timeline);
        if self.crop_mode.is_some() && self.crop_mode != self.view.selected {
            self.crop_mode = None;
        }
        self.recovery_window(ctx);
        self.export_window(ctx);
        self.update_overlay(ctx);
        if self.player.clock.playing() {
            ctx.request_repaint();
        }
    }
}

fn res_label(h: u32, canvas: Canvas) -> String {
    let (w, hh) = export::output_size(canvas.size(), h);
    let name = match h {
        1440 => "1440p (2K)".to_string(),
        2160 => "2160p (4K)".to_string(),
        _ => format!("{h}p"),
    };
    let source = if h == canvas.short_side() {
        " · source"
    } else {
        ""
    };
    format!("{name} · {w}×{hh}{source}")
}

fn fps_label(f: f64, source: f64) -> String {
    if f <= 0.0 {
        format!("Source ({source:.2})")
    } else if f.fract() == 0.0 {
        format!("{f:.0}")
    } else {
        format!("{f:.3}")
    }
}

fn human_secs(s: f64) -> String {
    if s < 60.0 {
        format!("{:.0} s", s.max(1.0))
    } else {
        format!("{:.0} min {:.0} s", (s / 60.0).floor(), s % 60.0)
    }
}

fn mb(bytes: f64) -> String {
    if bytes >= 1e9 {
        format!("{:.2} GB", bytes / 1e9)
    } else {
        format!("{:.1} MB", bytes / 1e6)
    }
}

/// Opens the folder containing `path` with the file selected.
fn reveal(path: &std::path::Path) {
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
