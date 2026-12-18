#[cfg(any(target_os = "macos", target_os = "linux"))]
mod color;
#[cfg(target_os = "linux")]
mod vulkan;
#[cfg(target_os = "macos")]
mod macos;
mod super_resolution;
#[cfg(target_os = "windows")]
mod windows;

use std::{
    cell::Cell,
    ffi::{CStr, c_void},
    ptr::{self, NonNull},
    sync::Arc,
    time::{Duration, Instant},
};

use libmpv2::{Error as MpvError, Mpv, mpv_error};
use libmpv2_sys as sys;
use media_core::playback::{
    BgraImage, Frame, FrameBackend, HardwareDecode, SharedFrame, SuperResolution, Target,
};

use super::software::SoftwareRenderer;
use super::wake::Wake;
use super_resolution::SuperResolutionState;
#[cfg(target_os = "linux")]
use vulkan::NativeRenderer;
#[cfg(target_os = "macos")]
use macos::NativeRenderer;
#[cfg(target_os = "windows")]
use windows::D3d11Renderer as NativeRenderer;

const DEFAULT_SIZE: [u32; 2] = [640, 360];

enum Output<'mpv> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    Gpu(Box<NativeRenderer<'mpv>>),
    Software(SoftwareRenderer<'mpv>),
}

pub struct Renderer<'mpv> {
    mpv: &'mpv Mpv,
    output: Output<'mpv>,
    pub(super) super_resolution: SuperResolutionState,
}

impl<'mpv> Renderer<'mpv> {
    pub fn software(
        mpv: &'mpv Mpv,
        hardware_decode: HardwareDecode,
        requested: SuperResolution,
    ) -> Result<Self, String> {
        let output = Output::Software(SoftwareRenderer::new(mpv)?);
        let _ = super_resolution::configure_color(mpv, false);
        let mut renderer = Self {
            mpv,
            output,
            super_resolution: SuperResolutionState::new(requested, false, false),
        };
        renderer.set_hardware_decode(hardware_decode)?;
        Ok(renderer)
    }

    pub fn has_gpu_output(&self) -> bool {
        !matches!(self.output, Output::Software(_))
    }

    pub fn new(
        mpv: &'mpv Mpv,
        hardware_decode: HardwareDecode,
        _super_resolution: SuperResolution,
        _target: Option<&Target>,
    ) -> Result<Self, String> {
        match mpv.set_property("options/hwdec-threads", 1_i64) {
            Ok(()) | Err(MpvError::Raw(mpv_error::PropertyNotFound)) => {}
            Err(error) => return Err(error.to_string()),
        }
        #[cfg(target_os = "linux")]
        let native =
            NativeRenderer::new(mpv, hardware_decode, _target.map(|Target::DmaBuf(target)| target));
        #[cfg(target_os = "macos")]
        let native = if matches!(_target, Some(Target::CoreVideo)) {
            NativeRenderer::new(mpv)
        } else {
            return Self::software(mpv, hardware_decode, _super_resolution);
        };
        #[cfg(target_os = "windows")]
        let native = NativeRenderer::new(mpv, _target.map(|Target::D3d11(target)| target));
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            let output = match native {
                Ok(renderer) => Output::Gpu(Box::new(renderer)),
                Err(error) => {
                    eprintln!("GPU 视频渲染初始化失败（{error}），已切换到软件输出");
                    return Self::software(mpv, hardware_decode, _super_resolution);
                }
            };
            #[cfg(target_os = "linux")]
            let compute = matches!(&output,Output::Gpu(gpu) if gpu.compute);
            #[cfg(not(target_os = "linux"))]
            let compute = false;
            let mut renderer = Self {
                mpv,
                output,
                super_resolution: SuperResolutionState::new(_super_resolution, true, compute),
            };
            renderer.set_hardware_decode(hardware_decode)?;
            Ok(renderer)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        Self::software(mpv, hardware_decode, _super_resolution)
    }

    pub fn set_hardware_decode(&mut self, mode: HardwareDecode) -> Result<(), String> {
        #[cfg(all(feature = "playback-test", target_os = "linux"))]
        let mode = if std::env::var_os("GILIGILI_TEST_SOFTWARE").is_some() {
            HardwareDecode::Off
        } else {
            mode
        };
        let value = match mode {
            HardwareDecode::Off => "no",
            HardwareDecode::Auto if self.has_gpu_output() => {
                if cfg!(target_os = "macos") {
                    "videotoolbox,auto"
                } else if cfg!(windows) {
                    "d3d11va,auto"
                } else {
                    "vaapi,auto"
                }
            }
            HardwareDecode::Auto | HardwareDecode::AutoCopy => "auto-copy",
        };
        self.mpv.set_property("hwdec", value).map_err(|error| error.to_string())
    }

    pub fn set_super_resolution(&mut self, mode: SuperResolution) {
        self.super_resolution.request(mode);
    }

    pub fn enhancement(&self) -> media_core::playback::Enhancement {
        let status = self.super_resolution.status;
        #[cfg(target_os = "macos")]
        if self.super_resolution.native_mode() == Some(macos::Mode::Apple)
            && let Output::Gpu(renderer) = &self.output
        {
            let state = renderer.apple_state();
            return media_core::playback::Enhancement {
                state,
                pipeline: status
                    .pipeline
                    .filter(|_| state == media_core::playback::EnhancementState::Submitted),
                ..status
            };
        }
        #[cfg(target_os = "macos")]
        if matches!(&self.output, Output::Gpu(renderer) if renderer.direct())
            && (status.state == media_core::playback::EnhancementState::Bypassed
                || self
                    .super_resolution
                    .native_mode()
                    .is_some_and(|mode| mode != macos::Mode::Direct))
        {
            return media_core::playback::Enhancement {
                state: media_core::playback::EnhancementState::Direct,
                pipeline: None,
                ..status
            };
        }
        status
    }

    pub(super) fn redraw(&mut self) {
        match &mut self.output {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            Output::Gpu(renderer) => renderer.redraw(),
            Output::Software(renderer) => renderer.redraw(),
        }
    }

    pub fn frame(
        &mut self,
        display_size: Option<[u32; 2]>,
        rotation: i64,
        viewport: [u32; 2],
        mirrored: bool,
    ) -> Result<Option<Frame>, String> {
        let video_size = display_size.unwrap_or(DEFAULT_SIZE);
        let size = fit(video_size, orient(viewport, rotation));
        let frame = match &mut self.output {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            Output::Gpu(renderer) => {
                let mut size = orient(size, rotation);
                if size[0].max(size[1]) > renderer.max_size {
                    size = fit(size, [renderer.max_size; 2]);
                }
                let sr = &mut self.super_resolution;
                let rotated = rotation.rem_euclid(360) != 0;
                let backend = if (mirrored && cfg!(target_os = "windows"))
                    || (!cfg!(target_os = "macos") && rotated)
                {
                    FrameBackend::Pixels
                } else {
                    renderer.backend()
                };
                let changed = sr.update(
                    self.mpv,
                    orient(size, rotation),
                    renderer.max_size,
                    backend,
                    #[cfg(target_os = "macos")]
                    {
                        !rotated
                    },
                )?;
                let limit = renderer.max_size;
                let mut render = |sr: &mut SuperResolutionState, redraw| {
                    let supports_hdr = renderer.supports_hdr();
                    let (size, output_changed) = sr.prepare_output(self.mpv, size, supports_hdr)?;
                    if redraw || output_changed {
                        #[cfg(target_os = "macos")]
                        renderer.cancel_submission();
                        renderer.redraw();
                    }
                    #[cfg(target_os = "macos")]
                    {
                        let tone_map = sr.native_pq() && sr.hdr == media_core::playback::HdrOutput::Off;
                        let frame =
                            renderer.frame(size, rotation, mirrored, sr.native_mode(), tone_map)?;
                        if let Some(Frame::Shared(SharedFrame::CoreVideo(buffer))) = &frame {
                            buffer.set_sdr_to_hdr(
                                sr.presentation.range == video_frame::VideoRange::Expand,
                            );
                        }
                        Ok(frame)
                    }
                    #[cfg(target_os = "linux")]
                    {
                        renderer.frame(
                            size,
                            rotation,
                            mirrored,
                            sr.presentation,
                            sr.status.pipeline.is_none() && !rotated && !sr.presentation.sharpen,
                            sr.native_pq() && backend == FrameBackend::DmaBuf,
                        )
                    }
                    #[cfg(target_os = "windows")]
                    renderer.frame(size, rotation, mirrored, sr.presentation)
                };
                let result = render(sr, changed);
                if sr.status.pipeline.is_some() && (result.is_err() || sr.failed()) {
                    sr.fallback(self.mpv, orient(size, rotation), limit)?;
                    render(sr, true)
                } else {
                    result
                }
            }
            Output::Software(renderer) => renderer
                .frame(size, rotation, mirrored)
                .map(|frame| frame.map(Frame::Pixels)),
        }?;
        if !mirrored {
            return Ok(frame);
        }
        #[cfg(target_os = "linux")]
        if matches!(&frame, Some(Frame::Shared(_))) {
            return Ok(frame);
        }
        #[cfg(target_os = "macos")]
        if matches!(&frame, Some(Frame::Shared(SharedFrame::CoreVideo(frame))) if frame.yuv().is_some())
        {
            return Ok(frame);
        }
        let Some(frame) = frame else {
            return Ok(None);
        };
        let mut image = match frame {
            Frame::Pixels(image) => image,
            Frame::Shared(frame) => self.capture(&frame)?,
        }
        .into_bgra();
        image::imageops::flip_horizontal_in_place(&mut image);
        Ok(Some(Frame::Pixels(BgraImage::from_bgra(image))))
    }

    pub(super) fn set_wake(&mut self, wake: Option<Arc<Wake>>) {
        self.context_mut().set_wake(wake);
    }

    #[cfg(any(test, not(target_os = "macos")))]
    pub(super) fn next_target(&mut self) -> Option<Instant> {
        let mut info = sys::mpv_render_frame_info { flags: 0, target_time: 0 };
        let request = param(
            sys::mpv_render_param_type_MPV_RENDER_PARAM_NEXT_FRAME_INFO,
            ptr::from_mut(&mut info).cast(),
        );
        let result =
            unsafe { sys::mpv_render_context_get_info(self.context_mut().context.as_ptr(), request) };
        if result < 0
            || info.flags != u64::from(sys::mpv_render_frame_info_flag_MPV_RENDER_FRAME_INFO_PRESENT)
            || info.target_time <= 0
        {
            return None;
        }
        let now = Instant::now();
        let clock = unsafe { sys::mpv_get_time_ns(self.mpv.ctx.as_ptr()) };
        let ahead = [info.target_time, info.target_time.saturating_mul(1000)]
            .into_iter()
            .map(|target| target.saturating_sub(clock))
            .find(|offset| (-100_000_000..=100_000_000).contains(offset))?;
        Some(now + Duration::from_nanos(ahead.max(0) as u64))
    }

    pub(super) fn take_render_time(&mut self) -> Option<Duration> {
        self.context_mut().render_time.take()
    }

    pub(super) fn take_target(&mut self) -> Option<Instant> {
        self.context_mut().target.take()
    }

    pub(super) fn trim(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        if let Output::Gpu(renderer) = &mut self.output {
            renderer.trim();
        }
    }

    pub(super) fn skip_covered(
        &mut self,
        pacer: &media_core::playback::FramePacer,
    ) -> Result<(), String> {
        let context = self.context_mut();
        if context
            .next_target()
            .is_some_and(|target| pacer.already_covered(target))
        {
            context.skip_frame()?;
        }
        Ok(())
    }

    pub(super) fn advance_frame(&mut self) -> Result<bool, String> {
        let context = self.context_mut();
        if !context.has_frame() {
            return Ok(false);
        }
        context.skip_frame()?;
        Ok(true)
    }

    fn context_mut(&mut self) -> &mut RenderContext<'mpv> {
        match &mut self.output {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            Output::Gpu(renderer) => renderer.context_mut(),
            Output::Software(renderer) => renderer.context_mut(),
        }
    }

    pub(super) fn needs_retry(&self) -> bool {
        match &self.output {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            Output::Gpu(renderer) => renderer.needs_retry(),
            Output::Software(_) => false,
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn has_deferred_submission(&self) -> bool {
        matches!(&self.output, Output::Gpu(renderer) if renderer.has_deferred_submission())
    }

    pub(super) fn import_failed(&self) -> bool {
        match &self.output {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            Output::Gpu(renderer) => renderer.import_failed(),
            Output::Software(_) => false,
        }
    }

    #[cfg(target_os = "macos")]
    pub fn discard_pending_frame(&mut self) {
        if let Output::Gpu(renderer) = &mut self.output {
            renderer.discard_pending_frame();
        }
    }

    pub fn capture(&self, _frame: &SharedFrame) -> Result<BgraImage, String> {
        #[cfg(target_os = "macos")]
        {
            let SharedFrame::CoreVideo(frame) = _frame;
            frame.capture()
        }
        #[cfg(not(target_os = "macos"))]
        match &self.output {
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Output::Gpu(renderer) => {
                #[cfg(target_os = "linux")]
                let frame = match _frame {
                    SharedFrame::DmaBuf(frame) => frame,
                    SharedFrame::Decoded(frame) => {
                        let image = frame.source.capture(frame.yuv, frame.output)?;
                        if !frame.mirrored {
                            return Ok(image);
                        }
                        let mut data = image.into_bgra();
                        image::imageops::flip_horizontal_in_place(&mut data);
                        return Ok(BgraImage::from_bgra(data));
                    }
                };
                #[cfg(target_os = "windows")]
                let SharedFrame::D3d11(frame) = _frame;
                renderer.capture(frame)
            }
            Output::Software(_) => Err("视频画面不可用".into()),
        }
    }
}

fn fit(size: [u32; 2], bounds: [u32; 2]) -> [u32; 2] {
    let [width, height] = size.map(|axis| u64::from(axis.max(1)));
    let [bound_w, bound_h] = bounds.map(u64::from);
    if bound_w == 0 || bound_h == 0 {
        return [width as u32, height as u32];
    }
    if width * bound_h > height * bound_w {
        [bound_w as u32, (height * bound_w / width).max(1) as u32]
    } else {
        [(width * bound_h / height).max(1) as u32, bound_h as u32]
    }
}

fn orient([width, height]: [u32; 2], rotation: i64) -> [u32; 2] {
    if rotation.rem_euclid(180) == 90 {
        [height, width]
    } else {
        [width, height]
    }
}

pub(super) fn render_image(
    size: [u32; 2],
    mut pixels: Vec<u8>,
    rotation: i64,
) -> Result<BgraImage, String> {
    for alpha in pixels.iter_mut().skip(3).step_by(4) {
        *alpha = 255;
    }
    let image = image::RgbaImage::from_raw(size[0], size[1], pixels).ok_or("视频画面尺寸无效")?;
    let image = match rotation.rem_euclid(360) {
        90 => image::imageops::rotate90(&image),
        180 => image::imageops::rotate180(&image),
        270 => image::imageops::rotate270(&image),
        _ => image,
    };
    Ok(BgraImage::from_bgra(image))
}

pub(super) struct RenderContext<'mpv> {
    context: NonNull<sys::mpv_render_context>,
    render_time: Cell<Option<Duration>>,
    target: Cell<Option<Instant>>,
    mpv: &'mpv Mpv,
    wake: Option<Arc<Wake>>,
}

impl<'mpv> RenderContext<'mpv> {
    pub(super) fn new(
        mpv: &'mpv Mpv,
        api: &CStr,
        extra: &[sys::mpv_render_param],
    ) -> Result<Self, String> {
        let mut context = ptr::null_mut();
        let mut params = smallvec::SmallVec::<[_; 5]>::new();
        params.push(param(
            sys::mpv_render_param_type_MPV_RENDER_PARAM_API_TYPE,
            api.as_ptr().cast_mut().cast(),
        ));
        params.extend_from_slice(extra);
        params.push(end_param());
        check(unsafe {
            sys::mpv_render_context_create(&mut context, mpv.ctx.as_ptr(), params.as_mut_ptr())
        })?;
        Ok(Self {
            context: NonNull::new(context).ok_or("播放器未返回渲染上下文")?,
            render_time: Cell::default(),
            target: Cell::default(),
            mpv,
            wake: None,
        })
    }

    fn set_wake(&mut self, wake: Option<Arc<Wake>>) {
        let callback = wake.as_ref().map(|_| Wake::on_render as _);
        let context = wake.as_ref().map_or(ptr::null_mut(), Wake::context);
        unsafe {
            sys::mpv_render_context_set_update_callback(self.context.as_ptr(), callback, context);
        }
        self.wake = wake;
    }

    pub(super) fn has_frame(&self) -> bool {
        let flags = unsafe { sys::mpv_render_context_update(self.context.as_ptr()) };
        flags & u64::from(sys::mpv_render_update_flag_MPV_RENDER_UPDATE_FRAME) != 0
    }

    fn next_target(&self) -> Option<Instant> {
        let mut info = sys::mpv_render_frame_info { flags: 0, target_time: 0 };
        let request = param(
            sys::mpv_render_param_type_MPV_RENDER_PARAM_NEXT_FRAME_INFO,
            ptr::from_mut(&mut info).cast(),
        );
        if unsafe { sys::mpv_render_context_get_info(self.context.as_ptr(), request) } < 0
            || info.flags != u64::from(sys::mpv_render_frame_info_flag_MPV_RENDER_FRAME_INFO_PRESENT)
        {
            return None;
        }
        let now = Instant::now();
        let clock = unsafe { sys::mpv_get_time_ns(self.mpv.ctx.as_ptr()) };
        let delta = target_offset(info.target_time, clock)?;
        now.checked_add(delta)
    }

    pub(super) fn skip_frame(&self) -> Result<(), String> {
        let mut skip = 1_i32;
        let mut block = 0_i32;
        self.render(&mut [
            param(
                sys::mpv_render_param_type_MPV_RENDER_PARAM_SKIP_RENDERING,
                ptr::from_mut(&mut skip).cast(),
            ),
            param(
                sys::mpv_render_param_type_MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                ptr::from_mut(&mut block).cast(),
            ),
            end_param(),
        ])
    }

    pub(super) fn render(&self, params: &mut [sys::mpv_render_param]) -> Result<(), String> {
        let skip = params
            .iter()
            .any(|param| param.type_ == sys::mpv_render_param_type_MPV_RENDER_PARAM_SKIP_RENDERING);
        if !skip {
            self.target.set(self.next_target());
        }
        let start = Instant::now();
        check(unsafe { sys::mpv_render_context_render(self.context.as_ptr(), params.as_mut_ptr()) })?;
        self.render_time.set((!skip).then(|| start.elapsed()));
        Ok(())
    }
}

fn target_offset(target: i64, clock_ns: i64) -> Option<Duration> {
    if target <= 0 || clock_ns <= 0 {
        return None;
    }
    let micros = target.saturating_mul(1000);
    let nanos = if micros.abs_diff(clock_ns) < target.abs_diff(clock_ns) {
        micros
    } else {
        target
    };
    let delay = Duration::from_nanos(u64::try_from(nanos - clock_ns).ok()?);
    (delay <= super::VIDEO_RENDER_LEAD).then_some(delay)
}

impl Drop for RenderContext<'_> {
    fn drop(&mut self) {
        if self.wake.is_some() {
            self.set_wake(None);
        }
        unsafe { sys::mpv_render_context_free(self.context.as_ptr()) };
    }
}

pub(super) fn param(type_: sys::mpv_render_param_type, data: *mut c_void) -> sys::mpv_render_param {
    sys::mpv_render_param { type_, data }
}

pub(super) fn end_param() -> sys::mpv_render_param {
    param(sys::mpv_render_param_type_MPV_RENDER_PARAM_INVALID, ptr::null_mut())
}

fn check(code: i32) -> Result<(), String> {
    if code < 0 {
        return Err(sys::mpv_error_str(code).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_clock_accepts_microseconds_and_nanoseconds_but_never_waits_on_stale_targets() {
        let clock = 150_000_000_000;
        for target in [150_012_000, 150_012_000_000] {
            assert_eq!(target_offset(target, clock), Some(Duration::from_millis(12)));
        }
        for target in [0, -1, clock - 1, clock + 2_000_000_000, i64::MAX] {
            assert_eq!(target_offset(target, clock), None);
        }
    }
}
