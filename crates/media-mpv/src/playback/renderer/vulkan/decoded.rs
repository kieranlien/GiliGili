use std::{
    ffi::c_void,
    os::fd::{BorrowedFd, AsFd, OwnedFd},
    ptr,
    sync::Arc,
};
use video_frame::{
    BgraImage, ImportFeedback, VideoRange,
    linux::{Decoded, DecodedSource, DmaPlane, Source},
    yuv::{Plane, Planes, Transfer, Yuv},
};
use super::super::color::Description;

#[repr(C)]
struct NativePlane {
    data: *const u8,
    fd: i32,
    stride: i32,
    offset: u32,
    modifier: u64,
}

#[repr(C)]
struct Native {
    owner: *mut c_void,
    release: Option<unsafe extern "C" fn(*mut c_void)>,
    download: Option<unsafe extern "C" fn(*mut c_void, *mut Native) -> bool>,
    planes: [NativePlane; 2],
    width: i32,
    height: i32,
    ten_bit: bool,
    pts: f64,
    description: Description,
}

struct Lease {
    image: Native,
    fds: Option<[OwnedFd; 2]>,
}

unsafe impl Send for Lease {}
unsafe impl Sync for Lease {}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(release) = self.image.release {
            unsafe { release(self.image.owner) };
        }
    }
}

impl Native {
    fn layout(&self, i: usize) -> Option<(usize, usize, usize, usize)> {
        let width = (self.width as usize).div_ceil(1 << i);
        let height = (self.height as usize).div_ceil(1 << i);
        let stride = usize::try_from(self.planes[i].stride).ok()?;
        let row = width * (1 << i) * (1 << usize::from(self.ten_bit));
        let len = stride.checked_mul(height - 1)?.checked_add(row)?;
        (stride >= row && len <= isize::MAX as usize).then_some((width, height, stride, len))
    }

    fn software(&self) -> Option<[Plane<'_>; 2]> {
        let plane = |i: usize| {
            let (width, height, stride, len) = self.layout(i)?;
            let data = self.planes[i].data;
            if data.is_null() {
                return None;
            }
            Some(Plane {
                width,
                height,
                stride,
                data: unsafe { std::slice::from_raw_parts(data, len) },
            })
        };
        Some([plane(0)?, plane(1)?])
    }
}

impl DecodedSource for Lease {
    fn planes(&self) -> Option<Source<'_>> {
        if let Some(fds) = &self.fds {
            Some(Source::Vaapi(std::array::from_fn(|i| {
                let p = &self.image.planes[i];
                DmaPlane {
                    fd: fds[i].as_fd(),
                    offset: p.offset,
                    stride: p.stride as u32,
                    modifier: p.modifier,
                }
            })))
        } else {
            self.image.software().map(Source::Software)
        }
    }

    fn capture(&self, yuv: Yuv, output: [u32; 2]) -> Result<BgraImage, String> {
        let copy;
        let image = if let Some(download) = self.image.download {
            let mut image: Native = unsafe { std::mem::zeroed() };
            if !unsafe { download(self.image.owner, &mut image) } {
                return Err("VA-API 截图下载失败".into());
            }
            copy = Lease { image, fds: None };
            if copy.image.width != self.image.width
                || copy.image.height != self.image.height
                || copy.image.ten_bit != self.image.ten_bit
            {
                return Err("VA-API 截图格式不一致".into());
            }
            &copy.image
        } else {
            &self.image
        };
        yuv.capture(image.software().ok_or("无效的视频平面")?, output)
    }
}

#[repr(C)]
pub(super) struct Request {
    data: *mut c_void,
    accept: unsafe extern "C" fn(*mut c_void, *const Native) -> bool,
}

pub(super) struct Sink {
    pub output: [u32; 2],
    pub range: VideoRange,
    pub mirrored: bool,
    pub feedback: Arc<ImportFeedback>,
    pub frame: Option<Decoded>,
}

impl Sink {
    pub fn request(&mut self) -> Request {
        Request { data: ptr::from_mut(self).cast(), accept }
    }

    fn receive(&self, image: &Native) -> Option<Decoded> {
        if image.owner.is_null()
            || image.release.is_none()
            || !(1..=16384).contains(&image.width)
            || !(1..=16384).contains(&image.height)
        {
            return None;
        }
        let color = image.description.color()?;
        let planes = if image.ten_bit {
            Planes::TenBit
        } else {
            Planes::EightBit
        };
        if !color.supports(planes) || (self.range == VideoRange::Pq && color.transfer != Transfer::Pq) {
            return None;
        }
        let fds = if image.download.is_some() {
            let duplicate = |i: usize| {
                image.layout(i)?;
                let fd = image.planes[i].fd;
                if fd < 0 {
                    return None;
                }
                unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned().ok()
            };
            Some([duplicate(0)?, duplicate(1)?])
        } else {
            image.software()?;
            None
        };
        Some(Decoded {
            tone: None,
            size: [image.width as u32, image.height as u32],
            output: self.output,
            mirrored: self.mirrored,
            range: self.range,
            yuv: Yuv { color, planes, pts: image.pts, generation: 0 },
            feedback: self.feedback.clone(),
            source: Box::new(Lease { image: unsafe { ptr::read(image) }, fds }),
        })
    }
}

unsafe extern "C" fn accept(data: *mut c_void, image: *const Native) -> bool {
    let sink = unsafe { &mut *data.cast::<Sink>() };
    sink.frame = sink.receive(unsafe { &*image });
    sink.frame.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn odd_p010_planes_reject_short_rows_and_release_only_after_last_reference() {
        unsafe extern "C" fn release(data: *mut c_void) {
            unsafe { &*data.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
        }
        let count = AtomicUsize::default();
        let mut native: Native = unsafe { std::mem::zeroed() };
        native.owner = ptr::from_ref(&count).cast_mut().cast();
        native.release = Some(release);
        native.width = 7;
        native.height = 5;
        native.ten_bit = true;
        native.planes[0].stride = 16;
        native.planes[1].stride = 14;
        assert_eq!(native.layout(0), Some((7, 5, 16, 78)));
        assert_eq!(native.layout(1), None);
        native.planes[1].stride = 16;
        assert_eq!(native.layout(1), Some((4, 3, 16, 48)));
        assert!(native.software().is_none());
        let lease = Arc::new(Lease { image: native, fds: None });
        let in_flight = lease.clone();
        drop(lease);
        assert_eq!(count.load(Ordering::Relaxed), 0);
        drop(in_flight);
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}
