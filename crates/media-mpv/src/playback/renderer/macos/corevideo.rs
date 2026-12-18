use std::{ffi::c_void, ptr::NonNull, sync::Arc};

use libmpv2_sys::mpv_render_context;
use objc2_core_foundation::CFRetained;
use objc2_core_video::*;
use video_frame::{ImportFeedback, macos::Frame};

use super::{super::RenderContext, metal::Pool};

#[repr(C)]
struct NativeFrame {
    buffer: *mut CVPixelBuffer,
    planes: [*const u8; 2],
    stride: [isize; 2],
    width: i32,
    height: i32,
    format: u32,
    pts: f64,
    generation: u64,
    description: super::super::color::Description,
}

type Sink = unsafe extern "C" fn(*mut c_void, *const NativeFrame) -> bool;
type Render = unsafe extern "C" fn(*mut mpv_render_context, Sink, *mut c_void) -> i32;

pub(super) struct CoreVideo {
    render: Render,
    pub(super) pool: Option<Pool>,
    pub(super) blocked: bool,
    pub(super) feedback: Arc<ImportFeedback>,
}

impl CoreVideo {
    pub(super) fn load() -> Option<Self> {
        let library = libmpv2_sys::library()?;
        let render = unsafe {
            *library
                .get::<Render>(crate::playback::library::CORE_VIDEO.to_bytes_with_nul())
                .ok()?
        };
        Some(Self {
            render,
            blocked: false,
            pool: None,
            feedback: Arc::default(),
        })
    }

    pub(super) fn import_failed(&self) -> bool {
        self.feedback.failure().is_some()
    }

    pub(super) fn frame(&mut self, context: &RenderContext<'_>) -> Result<Option<Arc<Frame>>, String> {
        self.blocked = false;
        let target = context.next_target();
        let mut request = Request { source: self, frame: Ok(None) };
        let start = std::time::Instant::now();
        let result = unsafe {
            (request.source.render)(context.context.as_ptr(), receive_frame, (&raw mut request).cast())
        };
        context.render_time.set(Some(start.elapsed()));
        if result < 0 {
            return Err("CoreVideo 不支持当前视频格式".into());
        }
        if result == 1 {
            context.target.set(target);
        }
        request.frame
    }
}

struct Request<'a> {
    source: &'a mut CoreVideo,
    frame: Result<Option<Arc<Frame>>, String>,
}

unsafe extern "C" fn receive_frame(request: *mut c_void, frame: *const NativeFrame) -> bool {
    let request = unsafe { &mut *request.cast::<Request<'_>>() };
    let frame = unsafe { &*frame };
    request.frame = unsafe { frame.receive(request.source) };
    true
}

impl NativeFrame {
    unsafe fn receive(&self, source: &mut CoreVideo) -> Result<Option<Arc<Frame>>, String> {
        if !self.pts.is_finite() || self.pts <= i64::MIN as f64 {
            return Err("视频帧时间戳无效".into());
        }
        let color = self.description.color().ok_or("CoreVideo 不支持当前色彩空间")?;
        let buffer = if let Some(buffer) = NonNull::new(self.buffer) {
            unsafe { CFRetained::retain(buffer) }
        } else {
            let size = [self.width, self.height].map(|n| n as u32);
            if size.into_iter().any(|n| n == 0 || n > 16384) {
                return Err("软解视频尺寸无效".into());
            }
            let pool = Pool::get(&mut source.pool, size, self.format)?;
            let Some(buffer) = pool.allocate()? else {
                source.blocked = true;
                return Ok(None);
            };
            let flags = CVPixelBufferLockFlags::empty();
            if unsafe { CVPixelBufferLockBaseAddress(&buffer, flags) } != kCVReturnSuccess {
                return Err("无法写入软解帧".into());
            }
            let result = unsafe { self.copy_planes(&buffer) };
            if unsafe { CVPixelBufferUnlockBaseAddress(&buffer, flags) } != kCVReturnSuccess {
                return Err("无法释放软解帧写入锁".into());
            }
            result?;
            buffer
        };
        Frame::new_yuv(buffer, color, self.pts, self.generation, source.feedback.clone())
            .map(|frame| Some(Arc::new(frame)))
            .ok_or_else(|| "CoreVideo 视频帧格式无效".into())
    }

    unsafe fn copy_planes(&self, buffer: &CVPixelBuffer) -> Result<(), String> {
        let bytes = if self.format == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
            || self.format == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange
        {
            2
        } else {
            1
        };
        for plane in 0..2 {
            let width = (self.width as usize).div_ceil(1 << plane) * (bytes << plane);
            let height = (self.height as usize).div_ceil(1 << plane);
            let dst = CVPixelBufferGetBaseAddressOfPlane(buffer, plane).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane);
            let src = self.planes[plane];
            if src.is_null()
                || dst.is_null()
                || stride < width
                || self.stride[plane].unsigned_abs() < width
                || CVPixelBufferGetHeightOfPlane(buffer, plane) < height
            {
                return Err("软解帧平面无效".into());
            }
            for y in 0..height {
                unsafe {
                    src.offset(y as isize * self.stride[plane])
                        .copy_to_nonoverlapping(dst.add(y * stride), width)
                };
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::CoreVideo;

    #[test]
    fn stock_library_preserves_the_render_api_without_the_extension() {
        crate::playback::load_library().unwrap();
        assert_ne!(unsafe { libmpv2_sys::mpv_client_api_version() }, 0);
        if std::env::var_os("GILIGILI_TEST_STOCK_LIBMPV").is_some() {
            assert!(CoreVideo::load().is_none());
        }
    }
}
