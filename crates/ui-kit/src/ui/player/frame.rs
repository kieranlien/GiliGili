use std::{
    cell::{Cell, RefCell},
    fs,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    AnyWindowHandle, App, BackgroundExecutor, Context, Div, Entity, EntityId, ObjectFit, Pixels,
    RenderImage, Size, Subscription, Task, Window, base::ElementExt, canvas, div, img, prelude::*, px,
    size,
};
use media_core::playback::{
    BgraImage, Command, DisplayTiming, Frame, OutputGate, PictureFit, Player, SharedFrame, StartupStage,
    StartupTrace,
};
use smallvec::smallvec;
use ui_core::playback::FrameOutput;

use super::{
    ASPECT_RATIO,
    statistics::{PaintRate, ViewRates},
};

#[derive(Clone)]
pub struct RenderedFrame {
    pub image: Arc<RenderImage>,
    shared: Option<SharedFrame>,
}

impl RenderedFrame {
    fn new(frame: Frame) -> Self {
        let (image, shared) = match frame {
            Frame::Pixels(pixels) => {
                (RenderImage::new(smallvec![image::Frame::new(pixels.into_bgra())]), None)
            }
            Frame::Shared(frame) => (RenderImage::from_video_frame(frame.clone()), Some(frame)),
        };
        Self { image: Arc::new(image), shared }
    }

    pub fn capture(
        &self,
        player: Option<&dyn Player>,
    ) -> impl Future<Output = Result<BgraImage, String>> + Send + use<> {
        self.capture_within(player, None)
    }

    pub fn capture_within(
        &self,
        player: Option<&dyn Player>,
        bounds: Option<[u32; 2]>,
    ) -> impl Future<Output = Result<BgraImage, String>> + Send + use<> {
        #[cfg(target_os = "macos")]
        let core_video = self.shared.clone();
        #[cfg(not(target_os = "macos"))]
        let capture = self
            .shared
            .as_ref()
            .map(|frame| Ok::<_, &str>(player.ok_or("播放器已关闭。")?.capture(frame.clone())));
        #[cfg(target_os = "macos")]
        let _ = player;
        #[cfg(not(target_os = "macos"))]
        let _ = bounds;
        let image = self.image.clone();
        async move {
            #[cfg(target_os = "macos")]
            if let Some(SharedFrame::CoreVideo(frame)) = core_video {
                return match bounds {
                    Some(bounds) => frame.capture_within(bounds),
                    None => frame.capture(),
                };
            }
            #[cfg(not(target_os = "macos"))]
            if let Some(capture) = capture {
                return capture?.await;
            }
            let size = image.size(0);
            let bytes = image.as_bytes(0).ok_or("截图中没有画面。")?;
            image::RgbaImage::from_raw(size.width.into(), size.height.into(), bytes.to_vec())
                .map(BgraImage::from_bgra)
                .ok_or_else(|| "截图尺寸无效。".into())
        }
    }
}

#[derive(Default)]
pub struct VideoFrame {
    pub current: Option<RenderedFrame>,
    held: Option<(RenderedFrame, Option<[u32; 2]>)>,
    first_paint: Option<Rc<FirstPaint>>,
    display: RefCell<Option<Rc<Display>>>,
    paints: PaintRate,
}

struct Display {
    window: AnyWindowHandle,
    interval: Option<Duration>,
    gate: OutputGate,
    last_visible: Cell<Option<Instant>>,
    feedback: Cell<FrameFeedback>,
    _observers: [Subscription; 2],
}

#[derive(Clone, Copy)]
enum FrameFeedback {
    Native,
    Ready(Instant),
    Pending(Instant),
    Stalled,
}

impl Display {
    fn check_feedback(self: &Rc<Self>, window: &Window, cx: &mut App) {
        let feedback = self.feedback.get();
        if matches!(feedback, FrameFeedback::Native | FrameFeedback::Stalled) {
            return;
        }
        let now = cx.background_executor().now();
        match feedback {
            FrameFeedback::Ready(last) if now.duration_since(last) >= Duration::from_millis(500) => {
                let weak = Rc::downgrade(self);
                let request = |window: &Window| {
                    self.feedback.set(FrameFeedback::Pending(now));
                    window.on_next_frame(move |window, cx| {
                        if let Some(display) = weak.upgrade() {
                            let now = cx.background_executor().now();
                            let previous = display.feedback.replace(FrameFeedback::Ready(now));
                            if matches!(previous, FrameFeedback::Stalled) && window.is_visible() {
                                window.refresh();
                            }
                        }
                    });
                };
                if self.window == window.window_handle() {
                    request(window);
                } else {
                    let _ = self.window.update(cx, |_, window, _| request(window));
                }
            }
            FrameFeedback::Pending(start) if now.duration_since(start) >= Duration::from_millis(250) => {
                self.feedback.set(FrameFeedback::Stalled);
                self.gate.set_video_visible(false);
            }
            _ => {}
        }
    }
}

struct FirstPaint {
    trace: Option<StartupTrace>,
    owner: EntityId,
    scheduled: Cell<bool>,
}

impl VideoFrame {
    pub fn hold(&mut self, display: Option<[u32; 2]>, cx: &mut Context<Self>) {
        self.end_first_paint(StartupStage::PlaybackCancelled);
        if let Some(frame) = self.current.take() {
            self.held = Some((frame, display));
            cx.notify();
        }
    }

    pub fn held(&self, fit: PictureFit, available: [f32; 2], output: FrameOutput<'_>) -> Option<Div> {
        let (frame, display) = self.held.as_ref()?;
        let (FrameOutput::Window(window) | FrameOutput::Preserve(window)) = output;
        let size = frame.image.size(0);
        let source = display.unwrap_or([size.width.into(), size.height.into()]);
        let (width, height) = video_layout(fit, available, Some(source), window.scale_factor());
        Some(
            div().absolute().inset_0().flex().items_center().justify_center().child(
                img(frame.image.clone())
                    .flex_none()
                    .w(px(width))
                    .h(px(height))
                    .object_fit(ObjectFit::Fill),
            ),
        )
    }

    fn take_image(&mut self) -> Option<RenderedFrame> {
        self.current.take().or_else(|| self.held.take().map(|(frame, _)| frame))
    }

    #[cfg(target_os = "linux")]
    pub fn set_window(frame: &Entity<Self>, player: &dyn Player, window: Option<&Window>, cx: &App) {
        if let Some(window) = window {
            Self::bind_display(frame, player, window, cx);
        } else {
            frame.read(cx).display.borrow_mut().take();
            player.output_gate().set_video_visible(false);
        }
    }

    pub fn bind_display(frame: &Entity<Self>, player: &dyn Player, window: &Window, cx: &App) {
        let handle = window.window_handle();
        let interval = window.refresh_interval(cx);
        let gate = player.output_gate();
        let mut display = frame.read(cx).display.borrow_mut();
        if display
            .as_ref()
            .is_some_and(|d| d.window == handle && d.interval == interval && d.gate.same_player(&gate))
        {
            return;
        }
        let weak = frame.downgrade();
        let observer = window.observe_window_display(move |window, cx| {
            if let Some(frame) = weak.upgrade() {
                frame.read(cx).display.borrow_mut().take();
                window.refresh();
            }
        });
        gate.set_video_visible(window.is_visible());
        let output = gate.clone();
        let visibility = window.observe_window_visibility(move |visibility, window, _| {
            output.set_video_visible(visibility.is_visible());
            if visibility.is_visible() {
                window.refresh();
            }
        });
        *display = Some(Rc::new(Display {
            window: handle,
            interval,
            gate,
            last_visible: Cell::default(),
            feedback: Cell::new(if ui_core::window::is_wayland(cx) {
                FrameFeedback::Ready(cx.background_executor().now())
            } else {
                FrameFeedback::Native
            }),
            _observers: [observer, visibility],
        }));
        player.send(Command::SetDisplay(
            interval.map(|interval| DisplayTiming { interval, sample: window.frame_time() }),
        ));
    }

    pub fn visible(&self) -> bool {
        self.display
            .borrow()
            .as_ref()
            .is_none_or(|display| display.gate.video_visible())
    }

    pub fn rates(&self, danmaku: Option<f64>) -> ViewRates {
        ViewRates {
            interval: self.display.borrow().as_ref().and_then(|d| d.interval),
            ui: self.paints.fps(),
            danmaku,
        }
    }

    pub fn replace(&mut self, frame: Option<Frame>, window: &mut Window, cx: &mut Context<Self>) {
        if frame.is_none() {
            self.clear(Some(window), cx);
            return;
        }
        if let Some(display) = self.display.get_mut()
            && display.gate.video_visible()
        {
            display.check_feedback(window, cx);
        }
        let new = frame.map(RenderedFrame::new);
        let presented = self.visible()
            && self.first_paint.is_none()
            && self
                .current
                .as_ref()
                .zip(new.as_ref())
                .is_some_and(|(old, new)| cx.present_video_image(&old.image, &new.image, window));
        self.swap_image(new, window, cx);
        if !presented {
            cx.notify();
        }
    }

    pub fn replace_for_layout(&mut self, frame: Frame, window: &mut Window, cx: &mut Context<Self>) {
        self.swap_image(Some(RenderedFrame::new(frame)), window, cx);
        cx.notify();
    }

    fn swap_image(&mut self, new: Option<RenderedFrame>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.take_image() {
            cx.drop_image(old.image, Some(window));
        }
        self.current = new;
    }

    pub fn clear(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.display.get_mut().take();
        self.paints = PaintRate::default();
        let tracking = self.first_paint.take().is_some();
        if let Some(old) = self.take_image() {
            cx.drop_image(old.image, window);
            cx.notify();
        } else if tracking {
            cx.notify();
        }
    }

    pub fn waiting_for_first_paint(&self) -> bool {
        self.current.is_none() || self.first_paint.is_some()
    }

    pub fn track_first_paint(&mut self, trace: Option<StartupTrace>, owner: EntityId) {
        self.first_paint = Some(Rc::new(FirstPaint { trace, owner, scheduled: Cell::default() }));
    }

    pub fn end_first_paint(&mut self, stage: StartupStage) {
        if let Some(paint) = self.first_paint.take()
            && !paint.scheduled.get()
            && let Some(trace) = paint.trace
        {
            trace.mark(stage);
        }
    }
}

impl Render for VideoFrame {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let display = self
            .display
            .get_mut()
            .as_ref()
            .filter(|d| d.window == window.window_handle())
            .map(Rc::downgrade);
        if display.is_some() {
            self.paints.record(window.frame_time());
        }
        let frame = cx.weak_entity();
        div()
            .relative()
            .size_full()
            .on_prepaint(move |bounds, window, cx| {
                let Some(output) = display.as_ref().and_then(std::rc::Weak::upgrade) else {
                    return;
                };
                if !window.is_visible() {
                    return;
                }
                let now = window.frame_time();
                if !bounds.intersect(&window.content_mask().bounds).is_empty() {
                    output.last_visible.set(Some(now));
                    if matches!(output.feedback.get(), FrameFeedback::Ready(_)) {
                        output.feedback.set(FrameFeedback::Ready(now));
                    }
                    if !output.gate.video_visible() {
                        output.gate.set_video_visible(true);
                    }
                } else if output.gate.video_visible() {
                    let weak = Rc::downgrade(&output);
                    window.defer(cx, move |_, _| {
                        if let Some(output) = weak.upgrade()
                            && output.last_visible.get() != Some(now)
                        {
                            output.gate.set_video_visible(false);
                        }
                    });
                }
            })
            .children(
                self.current
                    .as_ref()
                    .map(|frame| img(frame.image.clone()).size_full().object_fit(ObjectFit::Fill)),
            )
            .children(self.first_paint.clone().map(|paint| {
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        if paint.scheduled.replace(true) {
                            return;
                        }
                        if let Some(trace) = paint.trace {
                            trace.mark(StartupStage::FirstFramePaintPass);
                        }
                        window.on_next_frame(move |_, cx| {
                            let completed = frame
                                .update(cx, |frame, _| {
                                    if frame
                                        .first_paint
                                        .as_ref()
                                        .is_some_and(|current| Rc::ptr_eq(current, &paint))
                                    {
                                        frame.first_paint = None;
                                        return true;
                                    }
                                    false
                                })
                                .unwrap_or(false);
                            if completed {
                                cx.notify(paint.owner);
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
            }))
    }
}

#[derive(Default)]
pub struct Brightness(f32);

impl Brightness {
    pub fn adjust(&mut self, delta: f32) -> String {
        self.0 = (self.0 - delta).clamp(0., 0.9);
        format!("亮度 {:.0}%", (1. - self.0) * 100.)
    }

    pub fn shade(&self) -> Option<Div> {
        (self.0 > 0.).then(|| div().absolute().inset_0().bg(gpui_kit::black().opacity(self.0)))
    }
}

pub fn render_frame(
    player: &dyn Player,
    fit: PictureFit,
    display_size: Option<[u32; 2]>,
    frame: &Entity<VideoFrame>,
    available: [f32; 2],
    output: FrameOutput<'_>,
    cx: &App,
) -> (Div, Size<Pixels>) {
    let window = match output {
        FrameOutput::Window(window) | FrameOutput::Preserve(window) => window,
    };
    let scale = window.scale_factor();
    let (width, height) = video_layout(fit, available, display_size, scale);
    if matches!(output, FrameOutput::Window(_)) {
        VideoFrame::bind_display(frame, player, window, cx);
        if !window.is_fullscreen_transitioning() {
            player.resize(width.min(available[0]), height.min(available[1]), scale);
        }
    }
    let picture = size(px(width), px(height));
    (
        div()
            .flex_none()
            .w(picture.width)
            .h(picture.height)
            .child(frame.clone()),
        picture,
    )
}

fn video_layout(mode: PictureFit, stage: [f32; 2], display: Option<[u32; 2]>, scale: f32) -> (f32, f32) {
    let [width, height] = stage;
    let [source_width, source_height] = display.unwrap_or([640, 360]);
    let source_width = (source_width as f32 / scale).max(1.);
    let source_height = (source_height as f32 / scale).max(1.);
    match mode {
        PictureFit::Stretch => (width, height),
        PictureFit::Width => (width, width * source_height / source_width),
        PictureFit::Height => (height * source_width / source_height, height),
        PictureFit::Original => (source_width, source_height),
        PictureFit::Auto | PictureFit::Crop | PictureFit::ScaleDown => {
            let x = width / source_width;
            let y = height / source_height;
            let scale = match mode {
                PictureFit::Crop => x.max(y),
                PictureFit::ScaleDown => x.min(y).min(1.),
                _ => x.min(y),
            };
            (source_width * scale, source_height * scale)
        }
        PictureFit::FourThree | PictureFit::SixteenNine => {
            let ratio = if mode == PictureFit::FourThree {
                4. / 3.
            } else {
                ASPECT_RATIO
            };
            let height = height.min(width / ratio);
            (height * ratio, height)
        }
    }
}

pub fn save_png(
    frame: RenderedFrame,
    player: Option<&dyn Player>,
    executor: &BackgroundExecutor,
) -> Task<Result<PathBuf, String>> {
    let image = frame.capture(player);
    executor.spawn(async move { write_png(image.await?) })
}

fn write_png(image: BgraImage) -> Result<PathBuf, String> {
    let directory = dirs::picture_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Pictures")))
        .ok_or("找不到图片目录。")?
        .join("GiliGili");
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let path = directory.join(format!("截图-{}.png", chrono::Local::now().format("%Y%m%d-%H%M%S-%9f")));
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|error| error.to_string())?;
    image
        .into_rgba()
        .write_to(file.as_file_mut(), image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    file.persist_noclobber(&path).map_err(|error| error.to_string())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use gpui_kit::{DisplayId, TestAppContext, TestDispatcher};
    use super::*;

    #[test]
    fn brightness_preserves_a_visible_picture_and_can_restore_full_output() {
        let mut light = Brightness::default();
        assert!(light.shade().is_none());
        assert_eq!(light.adjust(-0.4), "亮度 60%");
        assert_eq!(light.adjust(-1.), "亮度 10%");
        assert!(light.shade().is_some());
        assert_eq!(light.adjust(1.), "亮度 100%");
        assert!(light.shade().is_none());
    }

    #[derive(Default)]
    struct Playback {
        gate: OutputGate,
        intervals: RefCell<Vec<Option<Duration>>>,
    }

    impl Player for Playback {
        fn output_gate(&self) -> OutputGate {
            self.gate.clone()
        }

        fn send(&self, command: Command) {
            if let Command::SetDisplay(timing) = command {
                self.intervals.borrow_mut().push(timing.map(|t| t.interval));
            }
        }

        fn resize(&self, _: f32, _: f32, _: f32) {}
    }

    #[test]
    fn stalled_wayland_output_waits_for_one_callback_and_resumes_when_painted() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let player = Playback::default();
        let (frame, cx) = app.add_window_view(|_, _| VideoFrame::default());
        let display = cx.update(|window, cx| {
            VideoFrame::bind_display(&frame, &player, window, cx);
            let display = frame.read(cx).display.borrow().as_ref().unwrap().clone();
            display
                .feedback
                .set(FrameFeedback::Ready(cx.background_executor().now()));
            display.check_feedback(window, cx);
            assert_eq!(window.simulate_next_frame(cx), 0);
            display
        });
        cx.dispatcher.advance_clock(Duration::from_secs(1));
        cx.update(|window, cx| {
            display.check_feedback(window, cx);
            display.check_feedback(window, cx);
            assert!(player.gate.video_visible());
        });
        cx.dispatcher.advance_clock(Duration::from_secs(1));
        cx.update(|window, cx| {
            display.check_feedback(window, cx);
            assert!(!player.gate.video_visible());
            assert_eq!(window.simulate_next_frame(cx), 1);
            window.draw(cx).clear(cx);
            assert!(player.gate.video_visible());
            assert_eq!(window.simulate_next_frame(cx), 0);
        });
    }

    #[test]
    fn only_the_current_video_window_controls_output() {
        use gpui_kit::WindowVisibility::{Hidden, Visible};

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let player = Playback::default();
        let parent = app.add_empty_window();
        let (frame, handle) = parent.update(|window, cx| {
            let frame = cx.new(|_| VideoFrame::default());
            VideoFrame::bind_display(&frame, &player, window, cx);
            (frame, window.window_handle())
        });
        parent.simulate_visibility_change(Hidden);
        assert!(!player.gate.video_visible());
        let pip = app.add_empty_window();
        pip.update(|window, cx| VideoFrame::bind_display(&frame, &player, window, cx));
        assert!(player.gate.video_visible());
        pip.simulate_window_visibility_change(handle, Visible);
        pip.simulate_window_visibility_change(handle, Hidden);
        assert!(player.gate.video_visible());
        pip.simulate_visibility_change(Hidden);
        assert!(!player.gate.video_visible());
        pip.simulate_visibility_change(Visible);
        assert!(player.gate.video_visible());
    }

    #[test]
    fn refresh_changes_rebind_without_resizing_or_overriding_the_main_view() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let cx = app.add_empty_window();
        let player = Playback::default();
        let frame = cx.update(|_, cx| cx.new(|_| VideoFrame::default()));
        let draw = |output: FrameOutput<'_>, cx: &App| {
            render_frame(&player, PictureFit::Auto, None, &frame, [640., 360.], output, cx);
        };
        cx.update(|window, cx| {
            draw(FrameOutput::Window(window), cx);
            draw(FrameOutput::Window(window), cx);
        });
        let interval = Duration::from_secs(1) / 120;
        cx.simulate_display_refresh_interval_change(DisplayId::new(1), Some(interval));
        cx.update(|window, cx| {
            draw(FrameOutput::Preserve(window), cx);
            assert_eq!(player.intervals.borrow().len(), 1);
            draw(FrameOutput::Window(window), cx);
        });
        cx.simulate_display_refresh_interval_change(DisplayId::new(1), None);
        cx.update(|window, cx| draw(FrameOutput::Window(window), cx));
        assert_eq!(
            player.intervals.take(),
            [Some(Duration::from_secs(1) / 60), Some(interval), None]
        );
    }
}
