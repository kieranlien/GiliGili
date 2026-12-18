mod decoded;
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr,
    sync::{Arc, Weak},
};

use gbm::{BufferObjectFlags, Device, Modifier};
use libmpv2::Mpv;
use libmpv2_sys as sys;
use media_core::playback::{BgraImage, Frame, FrameBackend, HardwareDecode, SharedFrame};
use video_frame::{
    ImportFeedback, Presentation, VideoRange,
    linux::{Buffer, Frame as Shared, Target, Tone},
    yuv::{HdrToSdr, Hdr10, Transfer},
};

use super::{RenderContext, end_param, param, render_image};

const SLOTS: usize = 4;
const INIT: u32 = 0x474701;
const TARGET: u32 = 0x474702;

#[repr(C)]
#[derive(Default)]
struct Config {
    render_fd: i32,
    max_size: u32,
    compute: bool,
    state: *mut c_void,
    download: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u8, usize) -> bool>,
    trim: Option<unsafe extern "C" fn(*mut c_void, u32)>,
}

#[repr(C)]
#[derive(Default)]
struct Output {
    width: u32,
    height: u32,
    index: u32,
    fd: i32,
    stride: u32,
    offset: u32,
    ten_bit: bool,
    mirror: bool,
    ready: i32,
    pixels: *mut u8,
    max_luma: f32,
    max_cll: f32,
}

struct Slot {
    buffer: Arc<Buffer>,
    lease: Weak<Shared>,
    mirrored: bool,
}

impl Slot {
    fn allocate(
        device: &Device<File>,
        [width, height]: [u32; 2],
        ten_bit: bool,
    ) -> Result<Self, String> {
        let modifier = Modifier::from(Buffer::MODIFIER);
        let bo = device
            .create_buffer_object_with_modifiers2::<()>(
                width,
                height,
                Buffer::format(ten_bit),
                std::iter::once(modifier),
                BufferObjectFlags::RENDERING,
            )
            .map_err(|e| format!("分配视频 DMA-BUF 失败（{e}）"))?;
        if bo.modifier() != modifier || bo.plane_count() != 1 {
            return Err("不支持的视频缓冲布局".into());
        }
        let buffer = Buffer {
            ten_bit,
            width,
            height,
            stride: bo.stride_for_plane(0),
            offset: bo.offset(0),
            fd: bo.fd().map_err(|e| e.to_string())?,
        };
        Ok(Self {
            buffer: Arc::new(buffer),
            lease: Weak::new(),
            mirrored: false,
        })
    }

    fn busy(&self) -> bool {
        self.lease.strong_count() != 0
    }
}

pub(super) struct NativeRenderer<'mpv> {
    context: RenderContext<'mpv>,
    config: Config,
    _node: Option<File>,
    device: Option<Device<File>>,
    slots: [Option<Slot>; SLOTS],
    feedback: Arc<ImportFeedback>,
    raw: Option<Arc<ImportFeedback>>,
    tone: Option<Arc<Tone>>,
    hdr: bool,
    redraw: bool,
    layout: Option<([u32; 2], i64, bool, bool)>,
    pub(super) max_size: u32,
    pub(super) compute: bool,
}

impl<'mpv> NativeRenderer<'mpv> {
    pub(super) fn new(
        mpv: &'mpv Mpv,
        hw: HardwareDecode,
        target: Option<&Target>,
    ) -> Result<Self, String> {
        let node = target
            .map(|t| OpenOptions::new().read(true).write(true).open(&t.render_node))
            .transpose()
            .map_err(|e| format!("打开 Vulkan 渲染节点失败（{e}）"))?;
        let mut config = Config {
            render_fd: node.as_ref().map_or(-1, AsRawFd::as_raw_fd),
            ..Default::default()
        };
        let context = RenderContext::new(
            mpv,
            c"giligili-vulkan-v2",
            &[param(INIT, ptr::from_mut(&mut config).cast())],
        )?;
        if config.state.is_null()
            || config.max_size == 0
            || config.download.is_none()
            || config.trim.is_none()
        {
            return Err("libmpv Vulkan 接口不可用".into());
        }
        if hw != HardwareDecode::Off
            && let Some(path) = target.and_then(|t| t.render_node.to_str())
        {
            let _ = mpv.set_property("vaapi-device", path);
        }
        let device = node.as_ref().and_then(|f| {
            f.try_clone()
                .and_then(Device::new)
                .map_err(|e| eprintln!("视频共享初始化失败（{e}）"))
                .ok()
        });
        Ok(Self {
            context,
            device,
            _node: node,
            slots: Default::default(),
            feedback: Default::default(),
            raw: Some(Arc::default()),
            tone: None,
            hdr: target.is_some_and(|t| t.hdr),
            redraw: false,
            layout: None,
            max_size: config.max_size,
            compute: config.compute,
            config,
        })
    }

    pub(super) fn backend(&self) -> FrameBackend {
        if self.device.is_some() && self.feedback.failure().is_none() {
            FrameBackend::DmaBuf
        } else {
            FrameBackend::Pixels
        }
    }

    pub(super) fn supports_hdr(&self) -> bool {
        self.hdr && self.backend() == FrameBackend::DmaBuf
    }

    pub(super) fn import_failed(&self) -> bool {
        self.device.is_some()
            && (self.feedback.failure().is_some()
                || self.raw.as_ref().is_some_and(|r| r.failure().is_some()))
    }

    pub(super) fn needs_retry(&self) -> bool {
        self.redraw
    }
    pub(super) fn redraw(&mut self) {
        self.redraw = true;
    }
    pub(super) fn context_mut(&mut self) -> &mut RenderContext<'mpv> {
        &mut self.context
    }

    fn release(&self, mask: u32) {
        if let Some(trim) = self.config.trim {
            unsafe { trim(self.config.state, mask) };
        }
    }

    pub(super) fn trim(&mut self) {
        self.tone = None;
        self.raw = self.device.as_ref().map(|_| Arc::default());
        if self.feedback.failure().is_none() {
            self.feedback = Arc::default();
        }
        let mut mask = 1 << SLOTS;
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.as_ref().is_some_and(|s| !s.busy()) {
                *slot = None;
                mask |= 1 << i;
            }
        }
        self.release(mask);
    }

    fn draw(&self, out: &mut Output, sink: Option<&mut decoded::Sink>) -> Result<(), String> {
        let mut block = 0_i32;
        let mut request = sink.map(decoded::Sink::request);
        self.context.render(&mut [
            param(TARGET, ptr::from_mut(out).cast()),
            param(
                sys::mpv_render_param_type_MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                ptr::from_mut(&mut block).cast(),
            ),
            request
                .as_mut()
                .map_or_else(end_param, |r| param(0x474703, ptr::from_mut(r).cast())),
            end_param(),
        ])
    }

    fn tone(&mut self, hdr: Hdr10) -> Arc<Tone> {
        let map = HdrToSdr::new(hdr);
        if let Some(tone) = &self.tone
            && tone.map == map
        {
            return tone.clone();
        }
        self.tone.insert(Arc::new(Tone { map, lut: map.lut() })).clone()
    }

    fn shared(
        &mut self,
        size: [u32; 2],
        range: VideoRange,
        direct: bool,
        pq: bool,
        mirrored: bool,
    ) -> Result<Option<Frame>, String> {
        let ten_bit = pq || range == VideoRange::Pq;
        let reusable = self.slots.iter().position(|slot| {
            slot.as_ref().is_some_and(|s| {
                !s.busy() && [s.buffer.width, s.buffer.height] == size && s.buffer.ten_bit == ten_bit
            })
        });
        let index = if let Some(i) = reusable {
            i
        } else {
            let Some(i) = self.slots.iter().position(|s| s.as_ref().is_none_or(|s| !s.busy())) else {
                return Ok(None);
            };
            let slot = Slot::allocate(self.device.as_ref().ok_or("缺少共享设备")?, size, ten_bit)?;
            self.release(1 << i);
            self.slots[i] = Some(slot);
            i
        };
        let buffer = self.slots[index].as_ref().ok_or("缺少视频缓冲区")?.buffer.clone();
        let mut out = Output {
            width: size[0],
            height: size[1],
            index: index as u32,
            fd: buffer.fd.as_raw_fd(),
            stride: buffer.stride,
            offset: buffer.offset,
            ten_bit,
            mirror: mirrored,
            ready: -1,
            ..Default::default()
        };
        let mut sink = self
            .raw
            .as_ref()
            .filter(|f| direct && Arc::strong_count(f) <= SLOTS)
            .map(|feedback| decoded::Sink {
                output: size,
                range,
                mirrored,
                feedback: feedback.clone(),
                frame: None,
            });
        let result = self.draw(&mut out, sink.as_mut());
        if let Some(mut frame) = sink.and_then(|s| s.frame) {
            if frame.yuv.color.transfer == Transfer::Pq && range != VideoRange::Pq {
                frame.tone = Some(self.tone(frame.yuv.color.hdr));
            }
            result?;
            #[cfg(feature = "playback-test")]
            {
                static TRACE: std::sync::Once = std::sync::Once::new();
                TRACE.call_once(|| {
                    eprintln!(
                        "Vulkan decoded {:?} {:?} {:?}",
                        match frame.source.planes() {
                            Some(video_frame::linux::Source::Vaapi(_)) => "vaapi",
                            _ => "software",
                        },
                        frame.yuv.planes,
                        frame.yuv.color
                    )
                });
            }
            return Ok(Some(Frame::Shared(SharedFrame::Decoded(Arc::new(frame)))));
        }
        if out.ready < 0 {
            result?;
            return Err("Vulkan 未导出视频同步文件".into());
        }
        let ready = unsafe { OwnedFd::from_raw_fd(out.ready) };
        result?;
        let mut frame = Shared::new(buffer, ready, self.feedback.clone());
        frame.range = range;
        if ten_bit && range != VideoRange::Pq {
            frame.tone = Some(self.tone(Hdr10 {
                max_luma: out.max_luma,
                max_cll: out.max_cll,
                ..Default::default()
            }));
        }
        let frame = Arc::new(frame);
        if let Some(slot) = &mut self.slots[index] {
            slot.lease = Arc::downgrade(&frame);
            slot.mirrored = mirrored;
        }
        Ok(Some(Frame::Shared(SharedFrame::DmaBuf(frame))))
    }

    pub(super) fn frame(
        &mut self,
        size: [u32; 2],
        rotation: i64,
        mirrored: bool,
        presentation: Presentation,
        direct: bool,
        pq: bool,
    ) -> Result<Option<Frame>, String> {
        let layout = (size, rotation, mirrored, direct);
        let has_frame = self.context.has_frame();
        if !has_frame
            && !self.redraw
            && !self.import_failed()
            && self.layout.is_none_or(|last| last == layout)
        {
            return Ok(None);
        }
        self.redraw = false;
        self.layout = Some(layout);
        if let Some(reason) = self.raw.as_ref().and_then(|raw| raw.failure()) {
            eprintln!("原始帧导入失败（{reason}），切换到 Vulkan 处理后共享");
            self.raw = None;
        }
        if self.device.is_some() {
            let error = if let Some(reason) = self.feedback.failure() {
                reason.to_owned()
            } else {
                match self.shared(size, presentation.range, direct, pq, mirrored) {
                    Ok(Some(frame)) => return Ok(Some(frame)),
                    Ok(None) => {
                        if has_frame {
                            self.context.skip_frame()?;
                        }
                        self.redraw = true;
                        return Ok(None);
                    }
                    Err(e) => e,
                }
            };
            eprintln!("视频共享失败（{error}），已切换到 Vulkan 像素输出");
            self.device = None;
            self.trim();
            if pq || presentation.range == VideoRange::Pq {
                self.redraw = true;
                return Ok(None);
            }
        }
        let mut pixels = vec![0; size[0] as usize * size[1] as usize * 4];
        let mut out = Output {
            width: size[0],
            height: size[1],
            index: SLOTS as u32,
            fd: -1,
            pixels: pixels.as_mut_ptr(),
            ..Default::default()
        };
        self.draw(&mut out, None)?;
        if !out.pixels.is_null() {
            return Err("Vulkan 读取视频像素失败".into());
        }
        Ok(Some(Frame::Pixels(image(size, pixels, None)?)))
    }

    pub(super) fn capture(&self, frame: &Shared) -> Result<BgraImage, String> {
        let (i, slot) = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|s| (i, s)))
            .find(|(_, s)| ptr::eq(s.lease.as_ptr(), frame))
            .ok_or("视频画面已经失效")?;
        let size = [frame.buffer.width, frame.buffer.height];
        let mut pixels = vec![0; size[0] as usize * size[1] as usize * 4];
        let download = self.config.download.ok_or("无法读取视频画面")?;
        if !unsafe { download(self.config.state, i as u32, pixels.as_mut_ptr(), pixels.len()) } {
            return Err("Vulkan 截图失败".into());
        }
        let image = image(
            size,
            pixels,
            frame
                .buffer
                .ten_bit
                .then(|| frame.tone.as_ref().map(|t| t.map).unwrap_or_default()),
        )?;
        if !slot.mirrored {
            return Ok(image);
        }
        let mut data = image.into_bgra();
        image::imageops::flip_horizontal_in_place(&mut data);
        Ok(BgraImage::from_bgra(data))
    }
}

fn image(size: [u32; 2], mut pixels: Vec<u8>, pq: Option<HdrToSdr>) -> Result<BgraImage, String> {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if let Some(tone) = pq {
            let packed = u32::from_le_bytes(*pixel);
            *pixel = tone.bgra([0, 10, 20].map(|shift| ((packed >> shift) & 1023u32) as f32 / 1023.));
        } else {
            pixel.swap(0, 2);
        }
    }
    render_image(size, pixels, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdr_readback_converts_rgba_to_opaque_bgra() {
        let data = image([2, 1], vec![255, 10, 0, 0, 0, 20, 255, 128], None).unwrap();
        assert_eq!(data.into_bgra().into_raw(), [0, 10, 255, 255, 255, 20, 0, 255]);
    }

    #[test]
    fn pq_readback_preserves_channel_order_and_ten_bit_precision() {
        let values = [511_u32, 302, 781];
        let packed = values[0] | values[1] << 10 | values[2] << 20 | 3 << 30;
        let data = image([1, 1], packed.to_le_bytes().to_vec(), Some(HdrToSdr::default())).unwrap();
        assert_eq!(
            data.into_bgra().into_raw(),
            video_frame::pq_to_bgra(values.map(|v| v as f32 / 1023.))
        );
    }
}
