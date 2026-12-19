mod camera;
mod fullscreen;

use ui_core::network::{Priority, ReadExecutor};
use std::{io::Cursor, sync::Arc};

use app_core::{SITE, comments::Picture, image_url};
use gpui_kit::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Div, Entity, FocusHandle, Image, ImageFormat,
    KeyDownEvent, MouseButton, ObjectFit, Pixels, Point, RenderImage, Size, Task, Window, WindowBounds,
    WindowDecorations, WindowOptions,
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Sizable, TitleBar, WindowExt,
        button::{Button, ButtonVariants},
        menu::{ContextMenuExt, PopupMenuItem},
    },
    div, img, point,
    prelude::*,
    px, rgb, rgba, size,
};
use media_core::{
    playback::{Command, Mode, Phase, PictureFit, Player, Status, SuperResolution},
    source::{Media, MediaCandidate, Source},
};
use smallvec::SmallVec;

use ui_core::{playback::FrameOutput, preferences::media::MediaPrefs};

use crate::ui::{
    self, Palette,
    player::frame::{VideoFrame, render_frame},
};

use super::{
    CloseGallery,
    export::{Save, SaveStatus, filename},
};

use camera::{Camera, tall};

const KEY_CONTEXT: &str = "CommentLightbox";
const NATIVE_BAR_HEIGHT: Pixels = px(38.);

gpui_kit::actions!(comment_lightbox, [CopyPhoto, SavePhoto, PreviousPhoto, NextPhoto]);

pub fn bind_keys(cx: &mut App) {
    use gpui_kit::{KeyBinding, NoAction};

    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("escape", NoAction, context),
        KeyBinding::new("space", NoAction, context),
        KeyBinding::new("cmd-w", NoAction, context),
        KeyBinding::new("ctrl-w", NoAction, context),
        KeyBinding::new("left", PreviousPhoto, context),
        KeyBinding::new("right", NextPhoto, context),
        KeyBinding::new("cmd-c", CopyPhoto, context),
        KeyBinding::new("ctrl-c", CopyPhoto, context),
        KeyBinding::new("cmd-s", SavePhoto, context),
        KeyBinding::new("ctrl-s", SavePhoto, context),
        KeyBinding::new("tab", NoAction, context),
        KeyBinding::new("shift-tab", NoAction, context),
    ]);
}

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub struct OpenLightbox {
    pub pictures: Arc<[Picture]>,
    pub index: usize,
}

#[derive(Clone)]
enum PictureWindow {
    Opening,
    Open(gpui_kit::AnyWindowHandle, gpui_kit::WeakEntity<Lightbox>),
    Closed,
}

impl gpui_kit::Global for PictureWindow {}

struct Origin {
    initial: Option<(Photo, Option<Arc<RenderImage>>)>,
    source: gpui_kit::WeakEntity<Lightbox>,
}

#[derive(Clone)]
pub(super) struct Photo {
    pub(super) original: Arc<Image>,
    pub(super) pixels: Arc<RenderImage>,
}

impl Photo {
    pub(super) fn clipboard_image(self) -> Option<Arc<Image>> {
        if self.original.format() == ImageFormat::Png {
            return Some(self.original);
        }
        let extent = self.pixels.size(0);
        let mut pixels = self.pixels.as_bytes(0)?.to_vec();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let image = image::RgbaImage::from_raw(extent.width.into(), extent.height.into(), pixels)?;
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).ok()?;
        Some(Arc::new(Image::from_bytes(ImageFormat::Png, png.into_inner())))
    }
}

struct Motion {
    player: Box<dyn Player>,
    frame: Entity<VideoFrame>,
    status: Status,
    _updates: Task<()>,
}

pub(super) enum Load {
    Loading { _task: Task<()> },
    Ready(Photo),
    Failed(String),
}

fn native_size(image: &RenderImage, window: &Window) -> Size<Pixels> {
    image
        .size(0)
        .map(|dimension| px(u32::from(dimension) as f32 / window.scale_factor()))
}

enum Presentation {
    Overlay,
    Independent,
    Fullscreen(fullscreen::Controls),
}

#[derive(Default)]
struct PhotoSwipe(Option<Pixels>);

impl PhotoSwipe {
    fn update(
        &mut self,
        phase: gpui_kit::TouchPhase,
        delta: Point<Pixels>,
        enabled: bool,
    ) -> Option<isize> {
        use gpui_kit::TouchPhase::*;
        if phase == Started {
            self.0 = (enabled && delta.x.abs() > delta.y.abs() * 1.3).then_some(px(0.));
        }
        let distance = self.0.as_mut()?;
        *distance += delta.x;
        let dx = *distance;
        if matches!(phase, Ended | Cancelled) {
            self.0 = None;
            if phase == Ended && dx.abs() >= px(56.) {
                return Some(if dx < px(0.) { 1 } else { -1 });
            }
        }
        Some(0)
    }
}

pub struct Lightbox {
    pictures: Arc<[Picture]>,
    index: usize,
    load: Load,
    rotated: Option<Arc<RenderImage>>,
    rotation: Option<Task<()>>,
    swipe: PhotoSwipe,
    camera: Camera,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
    presentation: Presentation,
    saving: SaveStatus,
    copying: Option<Task<()>>,
    feedback: Option<(&'static str, Entity<ui::feedback::Feedback>)>,
    notice: Option<String>,
    motion: Option<Result<Motion, String>>,
}

impl Load {
    pub(super) fn start<T: 'static>(
        url: String,
        cx: &mut Context<T>,
        finish: impl FnOnce(&mut T, Self) + 'static,
    ) -> Self {
        let app = ui_core::services::application(cx);
        let svg = cx.svg_renderer();
        let fetch = cx.background_executor().spawn_read(Priority::Interactive, async move {
            let bytes = app.catalog().original_cover(&url).map_err(|error| error.to_string())?;
            let format = image::guess_format(&bytes)
                .ok()
                .and_then(|format| ImageFormat::from_mime_type(format.to_mime_type()))
                .ok_or("图片格式不受支持。")?;
            let original = Arc::new(Image::from_bytes(format, bytes.to_vec()));
            let pixels = original.to_image_data(svg).map_err(|error| error.to_string())?;
            Ok::<_, String>(Photo { original, pixels })
        });
        let task = cx.spawn(async move |view, cx| {
            let result = fetch.await;
            let _ = view.update(cx, |view, cx| {
                finish(
                    view,
                    match result {
                        Ok(photo) => Load::Ready(photo),
                        Err(error) => Load::Failed(error),
                    },
                );
                cx.notify();
            });
        });
        Load::Loading { _task: task }
    }

    pub(super) fn photo(&self) -> Option<&Photo> {
        match self {
            Self::Ready(photo) => Some(photo),
            _ => None,
        }
    }
}

impl Lightbox {
    pub fn new(open: OpenLightbox, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_image(open, None, Presentation::Overlay, window, cx)
    }

    fn with_image(
        open: OpenLightbox,
        initial: Option<(Photo, Option<Arc<RenderImage>>)>,
        presentation: Presentation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let previous_focus = matches!(presentation, Presentation::Overlay)
            .then(|| window.focused(cx))
            .flatten();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let (load, rotated) = Self::load(&open, initial, cx);
        Self {
            pictures: open.pictures,
            index: open.index,
            load,
            rotated,
            rotation: None,
            swipe: PhotoSwipe::default(),
            camera: Camera::new(matches!(presentation, Presentation::Fullscreen(_))),
            focus,
            previous_focus,
            presentation,
            saving: SaveStatus::Ready,
            copying: None,
            feedback: None,
            notice: None,
            motion: None,
        }
    }

    pub(super) fn inspect(
        url: String,
        photo: Photo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let size = photo.pixels.size(0).map(u32::from);
        let open = OpenLightbox {
            pictures: [Picture {
                url,
                width: size.width,
                height: size.height,
                motion: None,
            }]
            .into(),
            index: 0,
        };
        let mut view = Self::with_image(open, Some((photo, None)), Presentation::Overlay, window, cx);
        view.camera.scale = Some(1.);
        view
    }

    pub fn close(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.stop_motion(cx);
        self.release_images(window.as_deref(), cx);
        if let (Some(window), Some(previous)) = (window, self.previous_focus.take()) {
            previous.focus(window, cx);
        }
    }

    fn release_images(&mut self, window: Option<&Window>, cx: &mut Context<Self>) {
        let original = self.photo().map(|photo| photo.pixels.clone());
        for image in original.into_iter().chain(self.rotated.take()) {
            if let Some(window) = window {
                window.defer(cx, |window, _| {
                    _ = window.drop_image(image);
                });
            } else {
                cx.defer(move |cx| cx.drop_image(image, None));
            }
        }
    }

    fn dismiss(&self, window: &mut Window, cx: &mut App) {
        if !matches!(self.presentation, Presentation::Overlay) {
            window.remove_window();
        } else {
            window.dispatch_action(Box::new(CloseGallery), cx);
        }
    }

    fn photo(&self) -> Option<&Photo> {
        self.load.photo()
    }

    fn image(&self) -> Option<&Arc<RenderImage>> {
        self.rotated
            .as_ref()
            .or_else(|| self.photo().map(|photo| &photo.pixels))
    }

    fn stop_motion(&mut self, cx: &mut Context<Self>) {
        if let Some(Ok(motion)) = self.motion.take()
            && let Some(image) = motion.frame.read(cx).current.clone()
        {
            cx.defer(move |cx| cx.drop_image(image.image, None));
        }
    }

    fn start_motion(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(url) = self.pictures[self.index].motion.clone() else {
            return;
        };
        let source = Source::Online(Media {
            audio_key: None,
            volume: None,
            candidates: vec![MediaCandidate { url: url.into(), audio: None }],
            referer: SITE.into(),
        });
        let mut output = MediaPrefs::default().output(false, SuperResolution::Off);
        output.volume.level = 0;
        let options = media_core::playback::Options {
            start: Default::default(),
            mode: Mode::Video,
            video: Default::default(),
            output,
            target: window.video_target(),
            mode_switch: false,
            startup_trace: None,
        };
        let backend = ui_core::services::playback_backend(cx);
        self.motion = Some(
            backend
                .start(
                    source,
                    "Live Photo".into(),
                    options,
                    ui_core::services::application(cx).catalog().user_agent(),
                )
                .map(|(player, mut updates)| Motion {
                    player,
                    frame: cx.new(|_| VideoFrame::default()),
                    status: Default::default(),
                    _updates: cx.spawn_in(window, async move |entity, cx| {
                        while let Some(update) = updates.next().await {
                            if entity
                                .update_in(cx, |view, window, cx| {
                                    let Some(Ok(motion)) = &mut view.motion else {
                                        return;
                                    };
                                    if let Some(image) = update.frame {
                                        motion.frame.update(cx, |frame, cx| {
                                            frame.replace(Some(image), window, cx);
                                        });
                                    }
                                    if let Some(status) = update.status {
                                        motion.status = status;
                                        cx.notify();
                                    }
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }),
                })
                .map_err(|error| error.to_string()),
        );
    }

    fn reset_image(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) {
        self.release_images(Some(window), cx);
        self.stop_motion(cx);
        self.swipe = PhotoSwipe::default();
        self.index = index;
        self.feedback = None;
        self.rotation = None;
        self.camera.reset();
        self.notice = None;
    }

    fn turn(&mut self, amount: isize, window: &Window, cx: &mut Context<Self>) {
        if let Some(index) = self
            .index
            .checked_add_signed(amount)
            .filter(|&index| index < self.pictures.len())
        {
            self.reset_image(index, window, cx);
            self.load = Load::start(self.pictures[index].url.clone(), cx, |view, load| view.load = load);
            cx.notify();
        }
    }

    fn zoom(
        &mut self,
        factor: f32,
        anchor: Option<Point<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.motion.is_none()
            && let Some(image) = self.image()
        {
            let native = native_size(image, window);
            let viewport = window.viewport_size();
            let scale = self.camera.scale(native, viewport);
            let anchor = anchor.unwrap_or(point(viewport.width / 2., viewport.height / 2.));
            self.camera
                .zoom(native, viewport, anchor, (scale * factor).clamp(0.1, 8.));
            cx.notify();
        }
    }

    fn toggle_size(&mut self, anchor: Option<Point<Pixels>>, window: &Window, cx: &mut Context<Self>) {
        if self.motion.is_some() {
            return;
        }
        if self.camera.scale.is_some() {
            self.camera.reset();
        } else if let Some(image) = self.image() {
            let viewport = window.viewport_size();
            let anchor = anchor.unwrap_or(point(viewport.width / 2., viewport.height / 2.));
            self.camera.zoom(native_size(image, window), viewport, anchor, 1.);
        }
        cx.notify();
    }

    fn motion_layer(&self, window: &Window, cx: &App) -> Option<Div> {
        let motion = self.motion.as_ref()?.as_ref().ok()?;
        let viewport = window.viewport_size();
        let top = if matches!(self.presentation, Presentation::Independent) {
            NATIVE_BAR_HEIGHT
        } else {
            px(0.)
        };
        let height = (viewport.height - top).max(px(0.));
        let (frame, _) = render_frame(
            motion.player.as_ref(),
            PictureFit::Auto,
            motion.status.display_size,
            &motion.frame,
            [viewport.width.into(), height.into()],
            FrameOutput::Window(window),
            cx,
        );
        Some(
            div()
                .absolute()
                .left_0()
                .top(top)
                .w(viewport.width)
                .h(height)
                .flex()
                .items_center()
                .justify_center()
                .child(frame),
        )
    }

    fn motion_controls(&self, cx: &Context<Self>) -> Option<Div> {
        self.pictures[self.index].motion.as_ref()?;
        let motion = self.motion.is_some();
        Some(
            div()
                .flex()
                .items_center()
                .gap_1()
                .children(
                    self.motion
                        .as_ref()
                        .and_then(|state| state.as_ref().ok())
                        .map(|motion| {
                            let playing = motion.status.phase == Phase::Playing;
                            icon_control(
                                "photo-motion-play",
                                if playing { IconName::Pause } else { IconName::Play },
                                if playing {
                                    "暂停 Live Photo"
                                } else {
                                    "播放 Live Photo"
                                },
                            )
                            .on_click(cx.listener(|view, _, _, _| {
                                if let Some(Ok(motion)) = &view.motion {
                                    motion.player.send(if motion.status.phase == Phase::Ended {
                                        Command::Replay { revision: 0 }
                                    } else {
                                        Command::TogglePause
                                    });
                                }
                            }))
                        }),
                )
                .child(
                    control(
                        "photo-motion-mode",
                        "实况",
                        if motion {
                            "查看静态图片"
                        } else {
                            "播放实况"
                        },
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        if view.motion.is_some() {
                            view.stop_motion(cx);
                        } else {
                            view.start_motion(window, cx);
                        }
                        cx.notify();
                    })),
                ),
        )
    }

    fn rotate(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.rotation.is_some() {
            return;
        }
        let Some(image) = self.image().cloned() else {
            return;
        };
        let rotate = cx.background_executor().spawn(async move {
            let mut frames = SmallVec::<[image::Frame; 1]>::new();
            for index in 0..image.frame_count() {
                let extent = image.size(index);
                let pixels = image::RgbaImage::from_raw(
                    extent.width.into(),
                    extent.height.into(),
                    image.as_bytes(index)?.to_vec(),
                )?;
                frames.push(image::Frame::from_parts(
                    image::imageops::rotate90(&pixels),
                    0,
                    0,
                    image.delay(index),
                ));
            }
            Some(Arc::new(RenderImage::new(frames)))
        });
        self.rotation = Some(cx.spawn_in(window, async move |view, cx| {
            let result = rotate.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.rotation = None;
                if let Some(image) = result {
                    if let Some(previous) = view.rotated.replace(image) {
                        cx.defer(move |cx| cx.drop_image(previous, None));
                    }
                    view.camera.reset();
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn confirm(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.feedback = Some((message, ui::feedback::Feedback::pulse(cx)));
        cx.notify();
    }

    fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.copying.is_some() {
            return;
        }
        let Some(photo) = self.photo().cloned() else {
            return;
        };
        self.notice = None;
        if photo.original.format() == ImageFormat::Png {
            cx.write_to_clipboard(ClipboardItem::new_image(&photo.original));
            self.confirm("已复制图片", cx);
            return;
        }
        let copy = cx.background_executor().spawn(async move { photo.clipboard_image() });
        let pictures = self.pictures.clone();
        let index = self.index;
        self.copying = Some(cx.spawn_in(window, async move |view, cx| {
            let image = copy.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.copying = None;
                if let Some(image) = &image {
                    cx.write_to_clipboard(ClipboardItem::new_image(image));
                    if view.index == index && Arc::ptr_eq(&pictures, &view.pictures) {
                        view.confirm("已复制图片", cx);
                    }
                } else {
                    view.notice = Some("复制图片失败。".into());
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(image) = self.photo().map(|photo| photo.original.clone()) else {
            return;
        };
        let extension = image.format().extension();
        let name = filename(&self.pictures[self.index].url, "bilibili-image");
        let stem = name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem);
        self.start_save(Save::Original { name: format!("{stem}.{extension}"), image }, window, cx);
    }

    fn start_save(&mut self, save: Save, window: &Window, cx: &mut Context<Self>) {
        if self.saving.pending() {
            return;
        }
        self.saving = SaveStatus::Pending;
        self.notice = None;
        save.start(window, cx, |view, status, cx| {
            if matches!(status, SaveStatus::Saved(_)) {
                view.confirm("已保存", cx);
            }
            view.saving = status;
        });
        cx.notify();
    }

    fn load(
        open: &OpenLightbox,
        initial: Option<(Photo, Option<Arc<RenderImage>>)>,
        cx: &mut Context<Self>,
    ) -> (Load, Option<Arc<RenderImage>>) {
        match initial {
            Some((photo, rotated)) => (Load::Ready(photo), rotated),
            None => (
                Load::start(open.pictures[open.index].url.clone(), cx, |view, load| view.load = load),
                None,
            ),
        }
    }

    fn origin(&self, cx: &Context<Self>) -> (OpenLightbox, Origin) {
        let open = OpenLightbox { pictures: self.pictures.clone(), index: self.index };
        let initial = self.photo().cloned().map(|photo| (photo, self.rotated.clone()));
        (open, Origin { initial, source: cx.weak_entity() })
    }

    fn pop_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (open, origin) = self.origin(cx);
        Self::open_window(open, Some(origin), window, cx);
    }

    pub(super) fn open_independent(open: OpenLightbox, window: &mut Window, cx: &mut App) {
        Self::open_window(open, None, window, cx);
    }

    fn open_window(open: OpenLightbox, from: Option<Origin>, window: &mut Window, cx: &mut App) {
        let (initial, source) =
            from.map_or((None, None), |origin| (origin.initial, Some(origin.source)));
        match cx.try_global::<PictureWindow>().cloned() {
            Some(PictureWindow::Opening) => return,
            Some(PictureWindow::Open(handle, weak)) => {
                if let Some(view) = weak.upgrade()
                    && handle
                        .update(cx, |_, target, cx| {
                            view.update(cx, |view, cx| {
                                view.reset_image(open.index, target, cx);
                                view.pictures = open.pictures.clone();
                                (view.load, view.rotated) = Self::load(&open, initial.clone(), cx);
                                view.focus.focus(target, cx);
                                target.activate_window();
                                cx.notify();
                            });
                        })
                        .is_ok()
                {
                    if source.is_some() {
                        window.dispatch_action(Box::new(CloseGallery), cx);
                    }
                    return;
                }
            }
            _ => {}
        }
        let display = window.display(cx);
        let screen = display.as_ref().map_or(window.viewport_size(), |d| d.bounds().size);
        let display = display.map(|d| d.id());
        let toast = &cx.theme().notification;
        let min_width = (toast.width + toast.margins.left + toast.margins.right).max(px(410.));
        let minimum = size(min_width, px(280.));
        let index = open.index;
        let picture = &open.pictures[index];
        let image = match &initial {
            Some((photo, rotated)) => native_size(rotated.as_ref().unwrap_or(&photo.pixels), window),
            None if picture.width > 0 && picture.height > 0 => {
                size(px(picture.width as f32), px(picture.height as f32))
                    .map(|axis| axis / window.scale_factor())
            }
            None => screen,
        };
        let bounds = Bounds::centered(display, camera::window_size(image, screen, minimum), cx);
        let mut options = WindowOptions {
            display_id: display,
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(minimum),
            window_decorations: Some(WindowDecorations::Client),
            ..TitleBar::window_options()
        };
        if let Some(titlebar) = &mut options.titlebar {
            titlebar.title = Some("看图器 · GiliGili".into());
        }
        cx.set_global(PictureWindow::Opening);
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| Self::with_image(open, initial, Presentation::Independent, window, cx))
        });
        let parent = window.window_handle();
        cx.spawn(async move |cx| {
            let result = opening.await;
            cx.update(|cx| {
                let state = match &result {
                    Ok((handle, view)) => PictureWindow::Open(*handle, view.downgrade()),
                    Err(_) => PictureWindow::Closed,
                };
                cx.set_global(state);
                let _ = parent.update(cx, |_, window, cx| {
                    let Some(source) = source else {
                        if let Err(error) = result {
                            window.push_notification(format!("无法打开独立窗口。{error}"), cx);
                        }
                        return;
                    };
                    let _ = source.update(cx, |view, cx| match result {
                        Ok(_) if view.index == index => view.dismiss(window, cx),
                        Ok(_) => {}
                        Err(error) => {
                            view.notice = Some(format!("无法打开独立窗口。{error}"));
                            cx.notify();
                        }
                    });
                });
            });
        })
        .detach();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if !event.is_held
            && (modifiers.control || modifiers.platform)
            && !modifiers.alt
            && !modifiers.shift
            && event.keystroke.key == "w"
        {
            self.dismiss(window, cx);
        } else if !modifiers.alt && !modifiers.platform && !modifiers.control {
            match event.keystroke.key.as_str() {
                "escape" | "space" if !event.is_held => self.dismiss(window, cx),
                "-" => self.zoom(0.8, None, window, cx),
                "=" | "+" => self.zoom(1.25, None, window, cx),
                "f" if !event.is_held => self.toggle_fullscreen(window, cx),
                "r" => self.rotate(window, cx),
                "z" if !event.is_held && ui_core::shortcuts::has_context(window, "InspectCover") => {
                    self.dismiss(window, cx);
                }
                "0" => {
                    self.camera.reset();
                    cx.notify();
                }
                _ => {}
            }
        }
        cx.stop_propagation();
    }

    fn toolbar(&self, scale: f32, cx: &Context<Self>) -> Div {
        let ready = self.photo().is_some();
        let still = self.motion.is_none();
        div()
            .absolute()
            .bottom_4()
            .left_0()
            .w_full()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_full()
                    .bg(rgba(0x21252cf5))
                    .occlude()
                    .border_1()
                    .border_color(rgba(0xffffff22))
                    .shadow_lg()
                    .when(still, |bar| {
                        bar.child(
                            icon_control("photo-smaller", IconName::Minus, "缩小 (-)")
                                .disabled(!ready)
                                .on_click(
                                    cx.listener(|view, _, window, cx| view.zoom(0.8, None, window, cx)),
                                ),
                        )
                        .child(
                            control(
                                "photo-fit",
                                format!("{:.0}%", scale * 100.),
                                if self.camera.scale.is_none() {
                                    "原始大小"
                                } else {
                                    "适应窗口 (0)"
                                },
                            )
                            .w(px(60.))
                            .px_0()
                            .font_features(ui::tabular_numbers())
                            .disabled(!ready)
                            .on_click(
                                cx.listener(|view, _, window, cx| view.toggle_size(None, window, cx)),
                            ),
                        )
                        .child(
                            icon_control("photo-larger", IconName::Plus, "放大 (+)")
                                .disabled(!ready)
                                .on_click(
                                    cx.listener(|view, _, window, cx| view.zoom(1.25, None, window, cx)),
                                ),
                        )
                        .child(
                            icon_control("photo-rotate", IconName::RotateCw, "顺时针旋转 (R)")
                                .disabled(!ready || self.rotation.is_some())
                                .on_click(cx.listener(|view, _, window, cx| view.rotate(window, cx))),
                        )
                        .child(div().w(px(1.)).h_4().mx_1().bg(rgba(0xffffff25)))
                    })
                    .child(
                        icon_control("photo-copy", IconName::Copy, "复制图片 (⌘/Ctrl+C)")
                            .disabled(!ready || self.copying.is_some())
                            .on_click(cx.listener(|view, _, window, cx| view.copy(window, cx))),
                    )
                    .child(
                        icon_control("photo-save", IconName::Download, "保存原图 (⌘/Ctrl+S)")
                            .disabled(!ready || self.saving.pending())
                            .on_click(cx.listener(|view, _, window, cx| view.save(window, cx))),
                    )
                    .when(matches!(self.presentation, Presentation::Independent), |bar| {
                        bar.child(
                            icon_control("photo-fullscreen", IconName::Maximize, "全屏 (F)").on_click(
                                cx.listener(|view, _, window, cx| view.toggle_fullscreen(window, cx)),
                            ),
                        )
                    })
                    .children(self.motion_controls(cx)),
            )
    }

    fn header(&self, frame: Option<Bounds<Pixels>>, cx: &Context<Self>) -> gpui_kit::AnyElement {
        let full = matches!(self.presentation, Presentation::Fullscreen(_));
        let overlaps = self.motion.is_some() || frame.is_some_and(|frame| frame.origin.y < px(44.));
        let label = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_xs()
            .font_features(ui::tabular_numbers())
            .when(self.pictures.len() > 1, |label| {
                label.child(format!("{} / {}", self.index + 1, self.pictures.len()))
            })
            .when(frame.is_some_and(|frame| tall(frame.size)), |label| label.child("长图"));
        if matches!(self.presentation, Presentation::Independent) {
            return cx
                .global::<ui_core::services::CurrentSettings>()
                .0
                .window
                .titlebar()
                .h(NATIVE_BAR_HEIGHT)
                .pl(px(if cfg!(target_os = "macos") { 78. } else { 12. }))
                .border_b_0()
                .bg(rgb(0x0a0c10))
                .child(label)
                .into_any_element();
        }
        div()
            .h(px(44.))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .when(overlaps, |bar| bar.bg(rgba(0x0a0c10aa)))
            .child(label)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .occlude()
                    .when(!full, |group| {
                        group
                            .child(
                                icon_control("photo-pop", IconName::ExternalLink, "在独立窗口打开")
                                    .disabled(self.photo().is_none())
                                    .on_click(
                                        cx.listener(|view, _, window, cx| view.pop_out(window, cx)),
                                    ),
                            )
                            .child(
                                icon_control("photo-fullscreen", IconName::Maximize, "全屏 (F)")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.toggle_fullscreen(window, cx)
                                    })),
                            )
                    })
                    .child(
                        icon_control(
                            "photo-close",
                            IconName::X,
                            if full {
                                "退出全屏 (Esc)"
                            } else {
                                "关闭 (Esc)"
                            },
                        )
                        .on_click(cx.listener(|view, _, window, cx| view.dismiss(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

fn control(id: &'static str, label: impl Into<gpui_kit::SharedString>, tooltip: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .label(label)
        .tooltip(tooltip)
        .accessibility_label(tooltip)
        .text_color(rgb(Palette::DARK.ink))
}

fn icon_control(id: &'static str, icon: IconName, tooltip: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .size(px(28.))
        .px_0()
        .rounded_md()
        .icon(Icon::new(icon).size(px(15.)))
        .tooltip(tooltip)
        .accessibility_label(tooltip)
        .text_color(rgb(Palette::DARK.ink))
}

impl Render for Lightbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let image = self.image().cloned();
        let extent = image.as_deref().map(|image| native_size(image, window));
        let still = self.motion.is_none();
        let motion_has_frame = self
            .motion
            .as_ref()
            .and_then(|motion| motion.as_ref().ok())
            .is_some_and(|motion| motion.frame.read(cx).current.is_some());
        let frame = extent.map(|native| self.camera.frame(native, viewport));
        let scale = extent.map_or(1., |native| self.camera.scale(native, viewport));
        let notice = self
            .notice
            .as_deref()
            .or_else(|| self.saving.message())
            .or_else(|| self.motion.as_ref()?.as_ref().err().map(String::as_str))
            .or_else(|| {
                self.feedback
                    .as_ref()
                    .and_then(|(message, pulse)| pulse.read(cx).active().then_some(*message))
            });
        let metadata = self
            .photo()
            .map(|photo| (photo.pixels.size(0), photo.original.format()));
        let controls = match &self.presentation {
            Presentation::Fullscreen(controls) => controls.visibility.shown(),
            _ => true,
        };
        let reading_height = self.camera.reading_height(viewport);
        let gallery = cx.weak_entity();
        let pictures = self.pictures.clone();
        let picture = pictures[self.index].clone();
        div()
            .id("comment-lightbox")
            .absolute()
            .inset_0()
            .occlude()
            .overflow_hidden()
            .bg(rgba(match self.presentation {
                Presentation::Overlay => 0x0a0c10d9,
                Presentation::Independent => 0x0a0c10ff,
                Presentation::Fullscreen(_) => 0x000000ff,
            }))
            .text_color(rgb(Palette::DARK.ink))
            .track_focus(&self.focus)
            .key_context("Modal CommentLightbox")
            .on_action(cx.listener(|view, _: &CopyPhoto, window, cx| view.copy(window, cx)))
            .on_action(cx.listener(|view, _: &SavePhoto, window, cx| view.save(window, cx)))
            .on_action(cx.listener(|view, _: &PreviousPhoto, window, cx| view.turn(-1, window, cx)))
            .on_action(cx.listener(|view, _: &NextPhoto, window, cx| view.turn(1, window, cx)))
            .on_key_down(cx.listener(Self::key_down))
            .when(matches!(self.presentation, Presentation::Fullscreen(_)), |root| {
                root.on_mouse_move(cx.listener(|view, event: &gpui_kit::MouseMoveEvent, window, cx| {
                    if let Presentation::Fullscreen(controls) = &mut view.presentation {
                        controls.moved(event.position, window, cx);
                    }
                }))
            })
            .on_pinch(cx.listener(|view, event: &gpui_kit::PinchEvent, window, cx| {
                if event.delta.is_finite() && event.delta != 0. {
                    view.zoom(1. + event.delta, Some(event.position), window, cx);
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .id("lightbox-canvas")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &gpui_kit::MouseDownEvent, _, cx| {
                            if still
                                && let Some(native) = extent
                                && view.camera.begin_drag(native, viewport, event.position)
                            {
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(move |view, event: &gpui_kit::MouseMoveEvent, _, cx| {
                        let changed = if event.pressed_button == Some(MouseButton::Left)
                            && let Some(native) = extent
                            && still
                        {
                            view.camera.drag_to(native, viewport, event.position)
                        } else {
                            view.camera.end_drag()
                        };
                        if changed {
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            if view.camera.end_drag() {
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            if view.camera.end_drag() {
                                cx.notify();
                            }
                        }),
                    )
                    .on_click(cx.listener(move |view, event, window, cx| {
                        let gpui_kit::ClickEvent::Mouse(event) = event else {
                            return;
                        };
                        if frame.is_some_and(|bounds| bounds.contains(&event.down.position)) || !still {
                            if event.up.click_count == 2 {
                                view.toggle_size(Some(event.up.position), window, cx);
                            }
                        } else if !matches!(view.presentation, Presentation::Independent)
                            && (event.up.position - event.down.position).magnitude() < 5.
                        {
                            view.dismiss(window, cx);
                        }
                    }))
                    .on_scroll(cx.listener(move |view, event: &gpui_kit::ScrollEvent, window, cx| {
                        let delta = event.delta.pixel_delta(px(24.));
                        if event.source == gpui_kit::ScrollSource::Touch {
                            let enabled = view.pictures.len() > 1
                                && frame.is_none_or(|bounds| bounds.size.width <= viewport.width);
                            if let Some(step) = view.swipe.update(event.touch_phase, delta, enabled) {
                                window.prevent_default();
                                if step != 0 {
                                    view.turn(step, window, cx);
                                }
                            } else if still && let Some(native) = extent {
                                view.camera.pan(native, viewport, delta);
                                cx.notify();
                            }
                        } else if still
                            && let Some(native) = extent
                            && tall(native)
                            && !event.modifiers.control
                            && !event.modifiers.platform
                        {
                            if frame.is_some_and(|frame| frame.size.height > reading_height) {
                                view.camera.pan(native, viewport, delta);
                                cx.notify();
                            }
                        } else if delta.y != px(0.) {
                            view.zoom(
                                (f32::from(delta.y) * 0.004).clamp(-0.5, 0.5).exp(),
                                Some(event.position),
                                window,
                                cx,
                            );
                        }
                        cx.stop_propagation();
                    }))
                    .children(image.zip(frame).filter(|_| !motion_has_frame).map(|(image, frame)| {
                        div()
                            .absolute()
                            .left(frame.origin.x)
                            .top(frame.origin.y)
                            .w(frame.size.width)
                            .h(frame.size.height)
                            .when(still, |picture| {
                                picture.cursor(if self.camera.is_dragging() {
                                    CursorStyle::ClosedHand
                                } else {
                                    CursorStyle::OpenHand
                                })
                            })
                            .child(
                                img(image)
                                    .id(("lightbox-picture", self.index))
                                    .size_full()
                                    .object_fit(ObjectFit::Fill),
                            )
                    }))
                    .children(self.motion_layer(window, cx))
                    .children(match &self.load {
                        _ if motion_has_frame => None,
                        Load::Loading { .. } => Some(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child("正在加载原图…"),
                        ),
                        Load::Failed(error) => Some(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .items_center()
                                .justify_center()
                                .child(format!("无法加载原图。{error}"))
                                .child(control("photo-retry", "重试", "重新加载原图").on_click(
                                    cx.listener(|view, _, _, cx| {
                                        cx.stop_propagation();
                                        view.load = Load::start(
                                            view.pictures[view.index].url.clone(),
                                            cx,
                                            |view, load| view.load = load,
                                        );
                                        cx.notify();
                                    }),
                                )),
                        ),
                        Load::Ready(_) => None,
                    })
                    .context_menu(move |menu, _, _| {
                        let menu = if let Some((size, format)) = metadata {
                            let label = format!(
                                "{} × {} · {}",
                                u32::from(size.width),
                                u32::from(size.height),
                                format.extension().to_ascii_uppercase()
                            );
                            menu.item(PopupMenuItem::new(label).disabled(true))
                        } else {
                            menu
                        };
                        let save = gallery.clone();
                        let link = picture.url.clone();
                        let url = image_url(&link);
                        let all = pictures.clone();
                        let menu = menu
                            .item(PopupMenuItem::new("保存原图").on_click(move |_, window, cx| {
                                let _ = save.update(cx, |view, cx| view.save(window, cx));
                            }))
                            .item(crate::ui::feedback::copy_text_item("复制图片链接", link));
                        let menu = if let Some(url) = url {
                            menu.item(
                                PopupMenuItem::new("在浏览器打开图片")
                                    .on_click(move |_, _, cx| cx.open_url(url.as_str())),
                            )
                        } else {
                            menu
                        };
                        let menu = if pictures.len() > 1 {
                            let save = gallery.clone();
                            menu.item(PopupMenuItem::new("保存全部图片").on_click(
                                move |_, window, cx| {
                                    let images = all.iter().map(|picture| picture.url.clone()).collect();
                                    let _ = save.update(cx, |view, cx| {
                                        view.start_save(Save::All(images), window, cx)
                                    });
                                },
                            ))
                        } else {
                            menu
                        };
                        if let Some(url) = picture.motion.clone() {
                            let save = gallery.clone();
                            menu.item(PopupMenuItem::new("保存 Live Photo 视频").on_click(
                                move |_, window, cx| {
                                    let _ = save.update(cx, |view, cx| {
                                        view.start_save(Save::Video(url.clone()), window, cx)
                                    });
                                },
                            ))
                        } else {
                            menu
                        }
                    }),
            )
            .when(controls, |root| {
                root.child(ui::theme::GalleryTheme::scope(self.toolbar(scale, cx), cx))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .w_full()
                            .child(ui::theme::GalleryTheme::scope(self.header(frame, cx), cx)),
                    )
                    .children(
                        [
                            (self.index > 0, -1, "photo-prev", IconName::ChevronLeft, "上一张 (←)"),
                            (
                                self.index + 1 < self.pictures.len(),
                                1,
                                "photo-next",
                                IconName::ChevronRight,
                                "下一张 (→)",
                            ),
                        ]
                        .into_iter()
                        .filter(|(show, step, ..)| {
                            *show
                                && match &self.presentation {
                                    Presentation::Fullscreen(controls) => controls.near_edge(*step),
                                    _ => true,
                                }
                        })
                        .map(|(_, step, id, icon, tip)| {
                            div()
                                .absolute()
                                .top(viewport.height / 2. - px(20.))
                                .when_else(step < 0, |button| button.left_2(), |button| button.right_2())
                                .rounded_full()
                                .occlude()
                                .bg(rgba(0x21252c88))
                                .hover(|style| style.bg(rgba(0x21252cee)))
                                .child(
                                    icon_control(id, icon, tip).size(px(40.)).rounded_full().on_click(
                                        cx.listener(move |view, _, window, cx| {
                                            view.turn(step, window, cx)
                                        }),
                                    ),
                                )
                        }),
                    )
                    .children(extent.filter(|native| still && tall(*native)).and_then(|_| {
                        let frame = frame?;
                        let track = reading_height;
                        if frame.size.height <= track {
                            return None;
                        }
                        let height = (track * (track / frame.size.height)).max(px(24.)).min(track);
                        let progress =
                            (self.camera.top() - frame.origin.y) / (frame.size.height - track);
                        Some(
                            div()
                                .absolute()
                                .right_1()
                                .top(self.camera.top() + (track - height) * progress)
                                .w(px(3.))
                                .h(height)
                                .rounded_full()
                                .bg(rgba(0xffffff66)),
                        )
                    }))
            })
            .children(notice.map(|notice| {
                div()
                    .absolute()
                    .left_0()
                    .top(px(52.))
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .rounded_full()
                            .bg(rgba(0x21252cf5))
                            .px_3()
                            .py_1()
                            .text_sm()
                            .child(notice.to_owned()),
                    )
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        PinchEvent, PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, TestAppContext,
        TestDispatcher, TouchPhase,
    };

    #[test]
    fn photo_swipe_waits_for_release_and_leaves_wide_images_to_pan() {
        use TouchPhase::*;
        let mut swipe = PhotoSwipe::default();
        let mut step = |phase, x, enabled| swipe.update(phase, point(px(x), px(0.)), enabled);
        assert_eq!(step(Started, -80., false), None);
        assert_eq!(step(Started, -20., true), Some(0));
        assert_eq!(step(Moved, -50., true), Some(0));
        assert_eq!(step(Ended, 0., true), Some(1));
        assert_eq!(step(Ended, 0., true), None);
        assert_eq!(step(Started, 90., true), Some(0));
        assert_eq!(step(Cancelled, 0., true), Some(0));
        assert_eq!(step(Started, 90., true), Some(0));
        assert_eq!(step(Ended, 0., true), Some(-1));
    }

    #[test]
    fn pinch_zooms_and_touch_scroll_pans_without_changing_scale() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (view, cx) = app.add_window_view(|window, cx| {
            ui::theme::apply(&Default::default(), window, "System", cx);
            let photo = Photo {
                original: Arc::new(Image::from_bytes(ImageFormat::Png, Vec::new())),
                pixels: Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
                    image::RgbaImage::new(800, 800),
                )])),
            };
            Lightbox::inspect(String::new(), photo, window, cx)
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewport = window.viewport_size();
            let position = point(viewport.width / 2., viewport.height / 2.);
            window.dispatch_event(
                PlatformInput::Pinch(PinchEvent {
                    position,
                    delta: 1.,
                    phase: TouchPhase::Started,
                    ..Default::default()
                }),
                cx,
            );
            let frame = |cx: &App, window: &Window| {
                let view = view.read(cx);
                assert_eq!(view.camera.scale, Some(2.));
                view.camera.frame(native_size(view.image().unwrap(), window), viewport)
            };
            let before = frame(cx, window);
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    source: ScrollSource::Touch,
                    position,
                    delta: ScrollDelta::Pixels(point(px(0.), px(-30.))),
                    touch_phase: TouchPhase::Started,
                    ..Default::default()
                }),
                cx,
            );
            assert_eq!(frame(cx, window).origin.y, before.origin.y - px(30.));
        });
    }
}
