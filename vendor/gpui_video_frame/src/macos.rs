use crate::yuv;

pub use yuv::{Color, HDR_LUT_EDGE, Hdr10, HdrToSdr, Matrix, Planes, Primaries, Range, Transfer, Yuv};

use std::{
    slice,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRow, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount,
    CVPixelBufferGetWidth, CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVReturnSuccess,
};

use crate::{BgraImage, ImportFeedback};

#[derive(Debug)]
pub struct Frame {
    image_buffer: CFRetained<CVPixelBuffer>,
    feedback: Arc<ImportFeedback>,
    yuv: Option<Yuv>,
    sdr_to_hdr: AtomicBool,
}

unsafe impl Send for Frame {}
unsafe impl Sync for Frame {}

impl Frame {
    pub fn new(image_buffer: CFRetained<CVPixelBuffer>, feedback: Arc<ImportFeedback>) -> Self {
        Self {
            image_buffer,
            feedback,
            yuv: None,
            sdr_to_hdr: AtomicBool::new(false),
        }
    }

    pub fn new_yuv(
        image_buffer: CFRetained<CVPixelBuffer>,
        color: Color,
        pts: f64,
        generation: u64,
        feedback: Arc<ImportFeedback>,
    ) -> Option<Self> {
        let (planes, range) = match CVPixelBufferGetPixelFormatType(&image_buffer) {
            objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange => {
                (Planes::EightBit, Range::Limited)
            }
            objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarFullRange => {
                (Planes::EightBit, Range::Full)
            }
            objc2_core_video::kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange => {
                (Planes::TenBit, Range::Limited)
            }
            objc2_core_video::kCVPixelFormatType_420YpCbCr10BiPlanarFullRange => {
                (Planes::TenBit, Range::Full)
            }
            _ => return None,
        };
        if color.range != range || CVPixelBufferGetPlaneCount(&image_buffer) != 2 {
            return None;
        }
        if !color.supports(planes) {
            return None;
        }
        let yuv = Yuv { color, pts, generation, planes };
        Some(Self {
            image_buffer,
            feedback,
            yuv: Some(yuv),
            sdr_to_hdr: AtomicBool::new(false),
        })
    }

    pub fn packed_pq(&self) -> bool {
        self.yuv.is_none()
            && CVPixelBufferGetPixelFormatType(&self.image_buffer)
                == objc2_core_video::kCVPixelFormatType_ARGB2101010LEPacked
    }

    pub fn set_sdr_to_hdr(&self, enabled: bool) {
        if self.yuv.is_none_or(|yuv| yuv.color.transfer != Transfer::Pq) && !self.packed_pq() {
            self.sdr_to_hdr.store(enabled, Ordering::Relaxed);
        }
    }

    pub fn sdr_to_hdr(&self) -> bool {
        self.sdr_to_hdr.load(Ordering::Relaxed)
    }

    pub fn yuv(&self) -> Option<Yuv> {
        self.yuv
    }

    pub fn image_buffer(&self) -> &CFRetained<CVPixelBuffer> {
        &self.image_buffer
    }

    pub fn size(&self) -> [u32; 2] {
        [
            CVPixelBufferGetWidth(&self.image_buffer) as u32,
            CVPixelBufferGetHeight(&self.image_buffer) as u32,
        ]
    }

    pub fn reject_import(&self, reason: impl FnOnce() -> String) {
        self.feedback.reject(reason);
    }

    pub fn capture(&self) -> Result<BgraImage, String> {
        self.capture_within(self.size())
    }

    pub fn capture_within(&self, [max_width, max_height]: [u32; 2]) -> Result<BgraImage, String> {
        let [width, height] = self.size();
        if width == 0 || height == 0 || max_width == 0 || max_height == 0 {
            return Err("视频帧尺寸无效".into());
        }
        let ratio = (f64::from(max_width) / f64::from(width))
            .min(f64::from(max_height) / f64::from(height))
            .min(1.);
        let output_width = ((f64::from(width) * ratio).round() as u32).max(1);
        let output_height = ((f64::from(height) * ratio).round() as u32).max(1);
        if let Some(yuv) = self.yuv {
            return self.capture_yuv(yuv, [output_width, output_height]);
        }
        let buffer = &self.image_buffer;
        let lock = CVPixelBufferLockFlags::ReadOnly;
        let status = unsafe { CVPixelBufferLockBaseAddress(buffer, lock) };
        if status != kCVReturnSuccess {
            return Err(format!("无法读取 CoreVideo 视频帧（{status}）"));
        }
        let stride = CVPixelBufferGetBytesPerRow(buffer);
        let base = CVPixelBufferGetBaseAddress(buffer).cast::<u8>();
        let mut image = image::RgbaImage::new(output_width, output_height);
        let row_bytes = width as usize * 4;
        let readable = !base.is_null() && stride >= row_bytes;
        if readable {
            let output_row_bytes = output_width as usize * 4;
            for (row, output) in image.as_mut().chunks_exact_mut(output_row_bytes).enumerate() {
                let source_y = row * height as usize / output_height as usize;
                let input = unsafe { slice::from_raw_parts(base.add(source_y * stride), row_bytes) };
                if self.packed_pq() {
                    for (column, pixel) in output.chunks_exact_mut(4).enumerate() {
                        let i = column * width as usize / output_width as usize * 4;
                        let value =
                            u32::from_le_bytes([input[i], input[i + 1], input[i + 2], input[i + 3]]);
                        let rgb = [20, 10, 0].map(|shift| ((value >> shift) & 1023_u32) as f32 / 1023.);
                        pixel.copy_from_slice(&crate::pq_to_bgra(rgb));
                    }
                } else if output_width == width {
                    output.copy_from_slice(input);
                    for alpha in output.iter_mut().skip(3).step_by(4) {
                        *alpha = 255;
                    }
                } else {
                    for (column, pixel) in output.chunks_exact_mut(4).enumerate() {
                        let offset = column * width as usize / output_width as usize * 4;
                        pixel.copy_from_slice(&[
                            input[offset],
                            input[offset + 1],
                            input[offset + 2],
                            255,
                        ]);
                    }
                }
            }
        }
        let status = unsafe { CVPixelBufferUnlockBaseAddress(buffer, lock) };
        if !readable || status != kCVReturnSuccess {
            return Err(format!("无法读取 CoreVideo 视频帧（{status}）"));
        }
        Ok(BgraImage::from_bgra(image))
    }

    fn capture_yuv(&self, yuv: Yuv, output: [u32; 2]) -> Result<BgraImage, String> {
        let buffer = &self.image_buffer;
        let flags = CVPixelBufferLockFlags::ReadOnly;
        let status = unsafe { CVPixelBufferLockBaseAddress(buffer, flags) };
        if status != kCVReturnSuccess {
            return Err(format!("无法读取 CoreVideo 视频帧（{status}）"));
        }
        let result = yuv_image(buffer, yuv, output);
        let status = unsafe { CVPixelBufferUnlockBaseAddress(buffer, flags) };
        if status != kCVReturnSuccess {
            return Err(format!("无法释放 CoreVideo 视频帧读取锁（{status}）"));
        }
        result
    }
}

use crate::yuv::Plane;

fn yuv_image(buffer: &CVPixelBuffer, yuv: Yuv, [width, height]: [u32; 2]) -> Result<BgraImage, String> {
    let plane = |index, channels| {
        let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, index);
        let width = CVPixelBufferGetWidthOfPlane(buffer, index);
        let height = CVPixelBufferGetHeightOfPlane(buffer, index);
        let base = CVPixelBufferGetBaseAddressOfPlane(buffer, index).cast::<u8>();
        let bytes = if yuv.planes == Planes::EightBit { 1 } else { 2 };
        if width == 0 || height == 0 || base.is_null() || stride < width * channels * bytes {
            return Err("YUV 视频帧的平面无效".to_owned());
        }
        let data = unsafe { slice::from_raw_parts(base, stride * height) };
        Ok(Plane { data, stride, width, height })
    };
    let luma = plane(0, 1)?;
    let chroma = plane(1, 2)?;
    yuv.capture([luma, chroma], [width, height])
}
