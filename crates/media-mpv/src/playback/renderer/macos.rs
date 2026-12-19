mod corevideo;
mod metal;
mod scaler;

use std::sync::Arc;

use libmpv2::Mpv;
use media_core::playback::{Frame, SharedFrame, EnhancementState};
use video_frame::{
    ImportFeedback,
    macos::{Planes, Transfer},
};

use super::RenderContext;

const POOL_CAPACITY: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FrameLayout {
    hdr_off: bool,
    size: [u32; 2],
    rotation: i64,
    mirrored: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Direct,
    Apple,
    Fsr,
    Spatial([u32; 2]),
    General { quality: bool },
    Anime4kS,
    Anime4kM,
}

pub(super) struct NativeRenderer<'mpv> {
    mpv: &'mpv Mpv,
    context: RenderContext<'mpv>,
    native: corevideo::CoreVideo,
    visible: Option<Presentation>,
    metal: Option<metal::Metal>,
    scaler: Option<scaler::Scaler>,
    pending: Option<metal::Submission>,
    layout: Option<FrameLayout>,
    redraw: bool,
    submission: Submission,
    pub(super) max_size: u32,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Submission {
    #[default]
    Idle,
    Blocked,
    Ready,
}

impl<'mpv> NativeRenderer<'mpv> {
    pub(super) fn new(mpv: &'mpv Mpv) -> Result<Self, String> {
        let native = corevideo::CoreVideo::load().ok_or("缺少 CoreVideo 输出扩展")?;
        let context = RenderContext::new(mpv, c"corevideo", &[])?;
        Ok(Self {
            mpv,
            context,
            native,
            visible: None,
            metal: None,
            scaler: None,
            pending: None,
            layout: None,
            redraw: false,
            submission: Submission::Idle,
            max_size: 16384,
        })
    }

    pub(super) fn backend(&self) -> media_core::playback::FrameBackend {
        media_core::playback::FrameBackend::CoreVideo
    }

    pub(super) fn supports_hdr(&self) -> bool {
        !self.import_failed()
    }

    pub(super) fn apple_state(&self) -> EnhancementState {
        self.scaler.as_ref().map_or(
            if self.layout.is_none() {
                EnhancementState::Pending
            } else {
                EnhancementState::Unavailable
            },
            |s| s.state,
        )
    }

    pub(super) fn direct(&self) -> bool {
        self.visible.as_ref().is_some_and(|frame| frame.mode == Mode::Direct)
    }

    pub(super) fn context_mut(&mut self) -> &mut RenderContext<'mpv> {
        &mut self.context
    }

    pub(super) fn needs_retry(&self) -> bool {
        self.submission == Submission::Blocked || self.native.blocked
    }

    pub(super) fn has_deferred_submission(&self) -> bool {
        self.submission == Submission::Ready
            && self.pending.is_none()
            && !self.scaler.as_ref().is_some_and(|s| s.pending)
    }

    pub(super) fn import_failed(&self) -> bool {
        self.native.import_failed()
    }

    pub(super) fn redraw(&mut self) {
        self.redraw = true;
    }

    pub(super) fn trim(&mut self) {
        self.scaler = None;
        self.discard_pending_frame();
        self.trim_metal();
        self.native.pool = None;
    }

    pub(super) fn frame(
        &mut self,
        size: [u32; 2],
        rotation: i64,
        mirrored: bool,
        native_mode: Option<Mode>,
        hdr_off: bool,
    ) -> Result<Option<Frame>, String> {
        if let Some(error) = self.native.feedback.failure() {
            return Err(format!("CoreVideo 导入失败（{error}）"));
        }
        let layout = FrameLayout { size, rotation, mirrored, hdr_off };
        let updated =
            self.context.has_frame() || self.native.blocked || self.submission == Submission::Ready;
        if let Some(scaler) = &mut self.scaler {
            match scaler.poll() {
                None if scaler.pending => {
                    if updated {
                        self.submission = Submission::Ready;
                    }
                    return Ok(None);
                }
                None => {}
                Some(scaler::Event::Unavailable) => return Err("Apple 低延迟超分不可用".into()),
                Some(scaler::Event::Ready) => self.redraw = self.visible.is_some(),
                Some(scaler::Event::Output(_)) if self.visible.is_none() => {}
                Some(scaler::Event::Failed(error)) => {
                    eprintln!("{error}，切换缩放算法");
                    return Err(error);
                }
                Some(scaler::Event::Output(None)) => {
                    self.submission = Submission::Blocked;
                    self.redraw = true;
                    return Ok(None);
                }
                Some(scaler::Event::Output(Some(output)))
                    if self.layout == Some(layout) && !self.redraw =>
                {
                    if updated {
                        self.submission = Submission::Ready;
                    }
                    let source = self.visible.as_ref().ok_or("超分缺少原始帧")?.source.clone();
                    let feedback = self.native.feedback.clone();
                    self.pending =
                        self.submit_metal(source, metal::Filter::Apple(output), mirrored, feedback)?;
                    if self.pending.is_none() {
                        self.redraw = true;
                        self.submission = Submission::Blocked;
                    }
                    return Ok(None);
                }
                Some(scaler::Event::Output(Some(_))) => self.redraw = true,
            }
        }
        let changed = self.redraw || self.layout.is_some_and(|previous| previous != layout);
        let requested = std::mem::take(&mut self.submission) != Submission::Idle || updated || changed;

        if let Some(pending) = self.pending.take() {
            match pending.complete() {
                Ok(false) => {
                    if updated {
                        self.submission = Submission::Ready;
                    }
                    self.pending = Some(pending);
                    return Ok(None);
                }
                Ok(true) if !changed => {
                    if updated {
                        self.submission = Submission::Ready;
                    }
                    return Ok(Some(Frame::Shared(SharedFrame::CoreVideo(pending.frame))));
                }
                Ok(true) => self.redraw = true,
                Err(error) => return Err(error),
            }
        }
        if !requested && !self.recover_first_frame() {
            return Ok(None);
        }

        let mode = native_mode.unwrap_or(Mode::Direct);
        let source = if !updated && let Some(frame) = &self.visible {
            frame.source.clone()
        } else if let Some(frame) = self.native.frame(&self.context)? {
            frame
        } else {
            return Ok(None);
        };
        let previous = self.layout.replace(layout);
        let force = std::mem::take(&mut self.redraw);
        let feedback = self.native.feedback.clone();
        let yuv = source.frame.yuv().ok_or("CoreVideo 缺少 YUV 参数")?;
        let tone_map = hdr_off && yuv.color.transfer == Transfer::Pq;
        let mode = if yuv.planes != Planes::EightBit || source.dovi.is_some() {
            Mode::Direct
        } else if mode == Mode::Apple {
            let config = scaler::Config::new(&source.frame, size);
            if self.scaler.as_ref().is_none_or(|s| s.config != config) {
                let wake = self.context.wake.clone().ok_or("超分缺少渲染通知")?;
                self.scaler = Some(scaler::Scaler::new(config, feedback.clone(), wake)?);
            }
            if let Some(scaler) = &mut self.scaler
                && scaler.state == EnhancementState::Submitted
            {
                scaler.submit(source.frame.clone())?;
                self.accept_native(source, mode);
                return Ok(None);
            }
            Mode::Direct
        } else {
            mode
        };
        if !updated
            && !force
            && previous == Some(layout)
            && self.visible.as_ref().is_some_and(|frame| frame.mode == mode)
        {
            return Ok(None);
        }
        if mode == Mode::Direct && !mirrored && rotation == 0 && !tone_map && source.dovi.is_none() {
            self.trim_metal();
            self.accept_native(source.clone(), mode);
            return Ok(Some(Frame::Shared(SharedFrame::CoreVideo(source.frame))));
        }
        let filter = match mode {
            Mode::Direct => metal::Filter::Transform { rotation, tone_map },
            Mode::Fsr => metal::Filter::Fsr(size),
            Mode::General { quality } => metal::Filter::General { quality },
            Mode::Spatial(target) => metal::Filter::Spatial(target),
            Mode::Anime4kS | Mode::Anime4kM => {
                metal::Filter::Anime4k { quality: mode == Mode::Anime4kM }
            }
            Mode::Apple => return Err("Apple 低延迟超分尚未完成".into()),
        };
        self.pending = self.submit_metal(source.clone(), filter, mirrored, feedback)?;
        self.accept_native(source, mode);
        if self.pending.is_none() {
            self.redraw = true;
            self.submission = Submission::Blocked;
        }
        Ok(None)
    }

    fn recover_first_frame(&self) -> bool {
        self.layout.is_none()
            && self
                .mpv
                .get_property::<i64>("frame-drop-count")
                .is_ok_and(|count| count > 0)
            && crate::playback::read_flag(self.mpv, "vo-configured").unwrap_or(false)
    }

    fn trim_metal(&mut self) {
        if let Some(metal) = &mut self.metal {
            metal.trim();
        }
    }

    fn accept_native(&mut self, source: corevideo::Source, mode: Mode) {
        self.visible = Some(Presentation { source, mode });
    }

    fn submit_metal(
        &mut self,
        source: corevideo::Source,
        filter: metal::Filter,
        mirrored: bool,
        feedback: Arc<ImportFeedback>,
    ) -> Result<Option<metal::Submission>, String> {
        objc2::rc::autoreleasepool(|_| {
            let wake = self.context.wake.clone().ok_or("Metal 缺少渲染通知")?;
            let metal = match &mut self.metal {
                Some(metal) => metal,
                None => self.metal.insert(metal::Metal::new()?),
            };
            metal.submit(source, filter, mirrored, feedback, wake)
        })
    }

    pub(super) fn discard_pending_frame(&mut self) {
        self.redraw = false;
        self.visible = None;
        self.layout = None;
        self.native.blocked = false;
        self.cancel_output();
    }

    pub(super) fn cancel_submission(&mut self) {
        self.scaler = None;
        self.cancel_output();
    }

    fn cancel_output(&mut self) {
        self.submission = Submission::Idle;
        self.pending = None;
    }
}

struct Presentation {
    source: corevideo::Source,
    mode: Mode,
}
