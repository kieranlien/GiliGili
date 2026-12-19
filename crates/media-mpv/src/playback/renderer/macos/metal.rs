use std::{
    cell::Cell,
    ptr::{self, NonNull},
    sync::Arc,
};

use block2::RcBlock;
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_core_foundation::{Type, CFBoolean, CFDictionary, CFNumber, CFRetained, CFType};
use objc2_core_video::*;
use objc2_foundation::NSString;
use objc2_metal::*;
use video_frame::{
    ImportFeedback,
    macos::{Frame, Planes, Yuv},
};

use super::corevideo::Source;
use crate::playback::wake::Wake;

type Object<T> = Retained<ProtocolObject<T>>;
type Texture = Object<dyn MTLTexture>;
type Pipeline = Object<dyn MTLComputePipelineState>;
type Encoder = ProtocolObject<dyn MTLComputeCommandEncoder>;

pub(super) struct Submission {
    command: Object<dyn MTLCommandBuffer>,
    pub(super) frame: Arc<Frame>,
}

impl Submission {
    pub(super) fn complete(&self) -> Result<bool, String> {
        match self.command.status() {
            MTLCommandBufferStatus::Completed => Ok(true),
            MTLCommandBufferStatus::Error => Err("Metal 视频指令执行失败".into()),
            _ => Ok(false),
        }
    }
}

pub(super) enum Filter {
    Transform { rotation: i64, tone_map: bool },
    Fsr([u32; 2]),
    Spatial([u32; 2]),
    Anime4k { quality: bool },
    General { quality: bool },
    Apple(Arc<Frame>),
}

pub(super) struct Metal {
    queue: Object<dyn MTLCommandQueue>,
    library: Object<dyn MTLLibrary>,
    transform: Pipeline,
    tone_map: Pipeline,
    dolby_vision: Option<Pipeline>,
    fsr: Option<Fsr>,
    spatial: Option<Pipeline>,
    restore: Option<Pipeline>,
    network: Option<Network>,
    general: Option<LumaNetwork>,
    pool: Option<Pool>,
}

fn pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    name: &str,
) -> Result<Pipeline, String> {
    let function = library
        .newFunctionWithName(&NSString::from_str(name))
        .ok_or_else(|| format!("Metal 找不到 {name}"))?;
    device
        .newComputePipelineStateWithFunction_error(&function)
        .map_err(|e| e.to_string())
}

impl Metal {
    pub(super) fn new() -> Result<Self, String> {
        let device = MTLCreateSystemDefaultDevice().ok_or("Metal 设备不可用")?;
        let queue = device.newCommandQueue().ok_or("Metal 指令队列不可用")?;
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(include_str!("video.metal")), None)
            .map_err(|e| e.to_string())?;
        let transform = pipeline(&device, &library, "transform_plane")?;
        let tone_map = pipeline(&device, &library, "tone_map")?;
        Ok(Self {
            queue,
            library,
            transform,
            tone_map,
            dolby_vision: None,
            fsr: None,
            spatial: None,
            restore: None,
            network: None,
            general: None,
            pool: None,
        })
    }

    pub(super) fn trim(&mut self) {
        self.network = None;
        self.pool = None;
        self.fsr = None;
        self.general = None;
    }

    pub(super) fn submit(
        &mut self,
        source: Source,
        filter: Filter,
        mirrored: bool,
        feedback: Arc<ImportFeedback>,
        wake: Arc<Wake>,
    ) -> Result<Option<Submission>, String> {
        let input = source.frame;
        let size = input.size();
        let output_size = match &filter {
            Filter::Transform { rotation, .. } => super::super::orient(size, *rotation),
            Filter::Apple(scaled) => scaled.size(),
            Filter::Anime4k { .. } | Filter::General { .. } => size.map(|x| x * 2),
            Filter::Fsr(target) => target.map(|n| n.next_multiple_of(2)),
            Filter::Spatial(target) => {
                let [w, h] = super::super::fit(size, *target);
                [w.min(size[0] * 2), h.min(size[1] * 2)].map(|v| v.next_multiple_of(2))
            }
        };
        let format = CVPixelBufferGetPixelFormatType(input.image_buffer());
        let pool = Pool::get(&mut self.pool, output_size, format)?;
        let Some(buffer) = pool.allocate()? else {
            return Ok(None);
        };
        let mut yuv = input.yuv().ok_or("Metal 缺少 YUV 参数")?;
        let device = self.queue.device();
        let src = planes(&device, input.image_buffer(), yuv.planes, MTLTextureUsage::ShaderRead)?;
        let dst = planes(&device, &buffer, yuv.planes, MTLTextureUsage::ShaderWrite)?;
        if !matches!(filter, Filter::Anime4k { .. }) {
            self.network = None;
        }
        if !matches!(filter, Filter::General { .. }) {
            self.general = None;
        }
        if !matches!(filter, Filter::Fsr(_)) {
            self.fsr = None;
        }
        let command = self.queue.commandBuffer().ok_or("Metal 指令缓冲区不可用")?;
        let encode = |work: &dyn Fn(&Encoder)| -> Result<(), String> {
            let encoder = command.computeCommandEncoder().ok_or("Metal 计算编码器不可用")?;
            work(&encoder);
            encoder.endEncoding();
            Ok(())
        };
        let [x, y] = yuv.color.chroma_offset;
        let params = [x, y, f32::from(mirrored), 0.];
        match &filter {
            Filter::General { quality } => {
                if self
                    .general
                    .as_ref()
                    .is_none_or(|model| model.quality != *quality || model.size != size)
                {
                    self.general = None;
                    self.general = Some(LumaNetwork::new(&device, &self.library, *quality, size)?);
                }
                let model = self.general.as_ref().ok_or("通用超分不可用")?;
                encode(&|encoder| model.encode(encoder, &src, &dst, params))?;
            }
            Filter::Anime4k { quality } => {
                if self
                    .network
                    .as_ref()
                    .is_none_or(|network| network.quality != *quality || network.size != size)
                {
                    self.network = None;
                    self.network = Some(Network::new(&device, &self.library, *quality, size)?);
                }
                let network = self.network.as_ref().ok_or("Anime4K 不可用")?;
                encode(&|encoder| network.encode(encoder, &src, &dst, yuv, mirrored))?;
            }
            Filter::Fsr(_) => {
                let fsr = match &self.fsr {
                    Some(fsr) if fsr.size == output_size => fsr,
                    _ => self.fsr.insert(Fsr::new(&device, &self.library, output_size)?),
                };
                encode(&|encoder| {
                    constants(encoder, 0, &params);
                    dispatch(encoder, &fsr.easu, &[&src[0], &src[1], &dst[1]], &fsr.intermediate);
                    dispatch(encoder, &fsr.rcas, &[&fsr.intermediate], &dst[0]);
                })?;
            }
            Filter::Spatial(_) => {
                let spatial = match &self.spatial {
                    Some(p) => p,
                    None => self.spatial.insert(pipeline(&device, &self.library, "spatial")?),
                };
                encode(&|encoder| {
                    constants(encoder, 0, &params);
                    dispatch(encoder, spatial, &[&src[0], &src[1], &dst[1]], &dst[0]);
                })?;
            }
            Filter::Apple(scaled) => {
                let restore = match &self.restore {
                    Some(p) => p,
                    None => self.restore.insert(pipeline(&device, &self.library, "restore_color")?),
                };
                let enhanced =
                    plane(&device, scaled.image_buffer(), yuv.planes, MTLTextureUsage::ShaderRead, 0)?;
                encode(&|encoder| {
                    constants(encoder, 0, &params);
                    dispatch(encoder, restore, &[&src[0], &src[1], &enhanced, &dst[1]], &dst[0]);
                })?;
            }
            Filter::Transform { rotation, tone_map } => {
                let turns = rotation.rem_euclid(360) as u32 / 90;
                let transform = [turns, u32::from(mirrored)];
                if source.dovi.is_some() || *tone_map {
                    let pipeline = if source.dovi.is_some() {
                        match &self.dolby_vision {
                            Some(pipeline) => pipeline,
                            None => self.dolby_vision.insert(pipeline(
                                &device,
                                &self.library,
                                "dolby_vision",
                            )?),
                        }
                    } else {
                        &self.tone_map
                    };
                    let full = yuv.color.range == video_frame::macos::Range::Full;
                    encode(&|encoder| {
                        constants(encoder, 0, &transform);
                        if let Some(mapping) = source.dovi.as_deref() {
                            constants(encoder, 1, std::slice::from_ref(mapping));
                        } else {
                            constants(encoder, 1, yuv.conversion().as_flattened());
                        }
                        constants(encoder, 2, &[x, y, f32::from(full), f32::from(*tone_map)]);
                        dispatch(encoder, pipeline, &[&src[0], &src[1], &dst[1]], &dst[0]);
                    })?;
                    if *tone_map {
                        yuv.color.primaries = video_frame::macos::Primaries::Bt709;
                        yuv.color.transfer = video_frame::macos::Transfer::Bt1886;
                        yuv.color.matrix = video_frame::macos::Matrix::Bt709;
                    }
                    yuv.color.chroma_offset = [-0.5; 2];
                } else {
                    encode(&|encoder| {
                        constants(encoder, 0, &transform);
                        for (input, output) in src.iter().zip(&dst) {
                            dispatch(encoder, &self.transform, &[input], output);
                        }
                    })?;
                    let [u, v] = match turns {
                        1 => [-y, x],
                        2 => [-x, -y],
                        3 => [y, -x],
                        _ => [x, y],
                    };
                    yuv.color.chroma_offset = [if mirrored { -u } else { u }, v];
                }
            }
        }
        if !matches!(filter, Filter::Transform { .. }) {
            yuv.color.chroma_offset = [0.; 2];
        }
        let frame = Arc::new(
            Frame::new_yuv(buffer, yuv.color, yuv.pts, yuv.generation, feedback)
                .ok_or("Metal 输出格式无效")?,
        );
        let resources = Cell::new(Some((input, filter, frame.clone())));
        let completed = RcBlock::new(move |_: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            drop(resources.take());
            wake.request_render();
        });
        unsafe { command.addCompletedHandler(RcBlock::as_ptr(&completed)) };
        command.commit();
        Ok(Some(Submission { command, frame }))
    }
}

fn descriptor(
    format: MTLPixelFormat,
    width: usize,
    height: usize,
    usage: MTLTextureUsage,
    storage: MTLStorageMode,
) -> Retained<MTLTextureDescriptor> {
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            format, width, height, false,
        )
    };
    desc.setStorageMode(storage);
    desc.setUsage(usage);
    desc
}

fn planes(
    device: &ProtocolObject<dyn MTLDevice>,
    buffer: &CVPixelBuffer,
    depth: Planes,
    usage: MTLTextureUsage,
) -> Result<[Texture; 2], String> {
    Ok([
        plane(device, buffer, depth, usage, 0)?,
        plane(device, buffer, depth, usage, 1)?,
    ])
}

fn plane(
    device: &ProtocolObject<dyn MTLDevice>,
    buffer: &CVPixelBuffer,
    depth: Planes,
    usage: MTLTextureUsage,
    i: usize,
) -> Result<Texture, String> {
    let surface = CVPixelBufferGetIOSurface(Some(buffer)).ok_or("Metal 视频帧缺少 IOSurface")?;
    let formats = match depth {
        Planes::EightBit => [MTLPixelFormat::R8Unorm, MTLPixelFormat::RG8Unorm],
        Planes::TenBit => [MTLPixelFormat::R16Unorm, MTLPixelFormat::RG16Unorm],
    };
    let desc = descriptor(
        formats[i],
        CVPixelBufferGetWidthOfPlane(buffer, i),
        CVPixelBufferGetHeightOfPlane(buffer, i),
        usage,
        MTLStorageMode::Shared,
    );
    device
        .newTextureWithDescriptor_iosurface_plane(&desc, &surface, i)
        .ok_or_else(|| format!("Metal 无法导入平面 {i}"))
}

pub(super) struct Pool {
    size: [u32; 2],
    format: u32,
    buffers: CFRetained<CVPixelBufferPool>,
    limit: CFRetained<CFDictionary>,
}

impl Pool {
    pub(super) fn get(slot: &mut Option<Self>, size: [u32; 2], format: u32) -> Result<&Self, String> {
        if slot
            .as_ref()
            .is_none_or(|pool| pool.size != size || pool.format != format)
        {
            *slot = Some(Self::new(size, format)?);
        }
        slot.as_ref().ok_or_else(|| "CoreVideo 帧池不可用".into())
    }

    fn new(size: [u32; 2], format: u32) -> Result<Self, String> {
        let surface = CFDictionary::<CFType, CFType>::empty();
        let attrs = CFDictionary::from_slices(
            &unsafe {
                [
                    kCVPixelBufferIOSurfacePropertiesKey,
                    kCVPixelBufferMetalCompatibilityKey,
                    kCVPixelBufferWidthKey,
                    kCVPixelBufferHeightKey,
                    kCVPixelBufferPixelFormatTypeKey,
                ]
            },
            &[
                &*surface as &CFType,
                CFBoolean::new(true),
                &CFNumber::new_i32(size[0] as i32),
                &CFNumber::new_i32(size[1] as i32),
                &CFNumber::new_i32(format as i32),
            ],
        );
        let mut pool = ptr::null_mut();
        let status = unsafe {
            CVPixelBufferPool::create(None, None, Some(attrs.as_opaque()), NonNull::from(&mut pool))
        };
        let pool = NonNull::new(pool)
            .filter(|_| status == kCVReturnSuccess)
            .ok_or_else(|| format!("CoreVideo 帧池创建失败（{status}）"))?;
        let limit = CFDictionary::from_slices(
            &[unsafe { kCVPixelBufferPoolAllocationThresholdKey }],
            &[&*CFNumber::new_i32(super::POOL_CAPACITY as i32)],
        );
        Ok(Self {
            size,
            format,
            buffers: unsafe { CFRetained::from_raw(pool) },
            limit: limit.as_opaque().retain(),
        })
    }

    pub(super) fn allocate(&self) -> Result<Option<CFRetained<CVPixelBuffer>>, String> {
        let mut buffer = ptr::null_mut();
        let status = unsafe {
            CVPixelBufferPool::create_pixel_buffer_with_aux_attributes(
                None,
                &self.buffers,
                Some(&self.limit),
                NonNull::from(&mut buffer),
            )
        };
        if status == kCVReturnWouldExceedAllocationThreshold {
            return Ok(None);
        }
        let buffer = NonNull::new(buffer)
            .filter(|_| status == kCVReturnSuccess)
            .ok_or_else(|| format!("CoreVideo 帧池分配失败（{status}）"))?;
        Ok(Some(unsafe { CFRetained::from_raw(buffer) }))
    }
}

fn dispatch(encoder: &Encoder, pipeline: &Pipeline, textures: &[&Texture], grid: &Texture) {
    encoder.setComputePipelineState(pipeline);
    for (index, texture) in textures.iter().copied().chain([grid]).enumerate() {
        unsafe { encoder.setTexture_atIndex(Some(texture), index) };
    }
    encoder.dispatchThreads_threadsPerThreadgroup(
        MTLSize {
            width: grid.width(),
            height: grid.height(),
            depth: 1,
        },
        MTLSize { width: 16, height: 8, depth: 1 },
    );
}

fn constants<T: Copy>(encoder: &Encoder, index: usize, values: &[T]) {
    unsafe { encoder.setBytes_length_atIndex(NonNull::from(values).cast(), size_of_val(values), index) };
}

struct Fsr {
    size: [u32; 2],
    easu: Pipeline,
    rcas: Pipeline,
    intermediate: Texture,
}

impl Fsr {
    fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
        size: [u32; 2],
    ) -> Result<Self, String> {
        let desc = descriptor(
            MTLPixelFormat::R16Float,
            size[0] as usize,
            size[1] as usize,
            MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite,
            MTLStorageMode::Private,
        );
        Ok(Self {
            size,
            easu: pipeline(device, library, "easu")?,
            rcas: pipeline(device, library, "rcas")?,
            intermediate: device.newTextureWithDescriptor(&desc).ok_or("FSR 临时纹理分配失败")?,
        })
    }
}

struct LumaNetwork {
    quality: bool,
    size: [u32; 2],
    features: Pipeline,
    layer: Pipeline,
    output: Pipeline,
    weights: Vec<Vec<half::f16>>,
    scratch: Vec<Texture>,
}

impl LumaNetwork {
    fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
        quality: bool,
        size: [u32; 2],
    ) -> Result<Self, String> {
        let channels = if quality { 4 } else { 2 };
        Ok(Self {
            quality,
            size,
            features: pipeline(device, library, "luma_features")?,
            layer: pipeline(device, library, "luma_layer")?,
            output: pipeline(device, library, "luma_output")?,
            weights: luma_weights(quality).ok_or("通用超分权重无效")?,
            scratch: scratch_textures(device, size, 3 * channels)?,
        })
    }

    fn encode(&self, encoder: &Encoder, src: &[Texture; 2], dst: &[Texture; 2], params: [f32; 4]) {
        let n = self.scratch.len() / 3;
        let features = &self.scratch[..n];
        for (index, texture) in features.iter().enumerate() {
            constants(encoder, 0, &self.weights[index]);
            constants(encoder, 1, &[u32::from(self.quality)]);
            dispatch(encoder, &self.features, &[&src[0]], texture);
        }
        let mut input = features;
        for layer in 1..=6 {
            let start = (2 - layer % 2) * n;
            let output = &self.scratch[start..start + n];
            let textures: [&Texture; 8] =
                std::array::from_fn(|i| if i < 4 { &input[i % n] } else { &features[i % n] });
            for (index, texture) in output.iter().take(if layer == 6 { 1 } else { n }).enumerate() {
                constants(encoder, 0, &self.weights[layer * n + index]);
                constants(encoder, 1, &[u32::from(self.quality), layer as u32, index as u32, 0]);
                dispatch(encoder, &self.layer, &textures, texture);
            }
            input = output;
        }
        let mut params = params;
        params[3] = f32::from(self.quality);
        constants(encoder, 0, &params);
        dispatch(encoder, &self.output, &[&src[0], &src[1], &input[0], &dst[0]], &dst[1]);
    }
}

fn luma_weights(quality: bool) -> Option<Vec<Vec<half::f16>>> {
    let source = if quality {
        include_str!("../shaders/ArtCNN_C4F16_Fragment.glsl")
    } else {
        include_str!("../shaders/fsrcnnx/FSRCNNX_x2_8-0-4-1.glsl")
    };
    let n = if quality { 4 } else { 2 };
    let mut layers = Vec::new();
    for line in source.lines().map(str::trim) {
        let values = if line.starts_with("vec4 result = vec4(") || line.starts_with("vec4 res = vec4(") {
            if layers.len() == n * 6 + 1 {
                break;
            }
            layers.push(Vec::new());
            line
        } else if line.starts_with("result += ")
            || line.starts_with("res += mat")
            || line.starts_with("res += vec")
        {
            line
        } else if line.starts_with("res = max") {
            line.split_once(" + ")?.1
        } else {
            continue;
        };
        let values = values.split_once('(')?.1.split_once(')')?.0;
        for number in values.split(',') {
            layers
                .last_mut()?
                .push(half::f16::from_f32(number.trim().parse().ok()?));
        }
    }
    for (index, values) in layers.iter().enumerate() {
        let expected = match (quality, index / n) {
            (true, 0) => 40,
            (true, _) => 580,
            (false, 0) => 104,
            (false, 5) => 40,
            (false, 6) => 292,
            _ => 296,
        };
        if values.len() != expected {
            return None;
        }
    }
    (layers.len() == n * 6 + 1).then_some(layers)
}

fn scratch_textures(
    device: &ProtocolObject<dyn MTLDevice>,
    size: [u32; 2],
    count: usize,
) -> Result<Vec<Texture>, String> {
    let desc = descriptor(
        MTLPixelFormat::RGBA16Float,
        size[0] as usize,
        size[1] as usize,
        MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite,
        MTLStorageMode::Private,
    );
    (0..count)
        .map(|_| {
            device
                .newTextureWithDescriptor(&desc)
                .ok_or_else(|| "Metal 临时纹理分配失败".to_owned())
        })
        .collect()
}

struct Network {
    quality: bool,
    size: [u32; 2],
    convert: Pipeline,
    convolve: Pipeline,
    upscale: Pipeline,
    weights: Vec<Vec<half::f16>>,
    scratch: Vec<Texture>,
}

impl Network {
    fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
        quality: bool,
        size: [u32; 2],
    ) -> Result<Self, String> {
        let weights = weights(quality).ok_or("Anime4K 权重无效")?;
        let scratch = scratch_textures(device, size, if quality { 7 } else { 2 })?;
        Ok(Self {
            quality,
            size,
            convert: pipeline(device, library, "convert_yuv")?,
            convolve: pipeline(device, library, "convolve")?,
            upscale: pipeline(device, library, if quality { "project" } else { "upscale" })?,
            weights,
            scratch,
        })
    }

    fn encode(
        &self,
        encoder: &Encoder,
        src: &[Texture; 2],
        dst: &[Texture; 2],
        yuv: Yuv,
        mirrored: bool,
    ) {
        let matrix = yuv.conversion();
        let offset = yuv.color.chroma_offset;
        constants(encoder, 0, matrix.as_flattened());
        constants(encoder, 1, &[offset[0], offset[1], f32::from(mirrored), 0.]);
        let scratch = &self.scratch;
        let last = scratch.len() - 1;
        dispatch(encoder, &self.convert, &[&src[0], &src[1], &dst[1]], &scratch[last]);
        let layers = if self.quality {
            &self.weights[..7]
        } else {
            &self.weights
        };
        for (i, weights) in layers.iter().enumerate() {
            constants(encoder, 0, weights);
            constants(encoder, 1, &[f32::from(i == 0)]);
            dispatch(
                encoder,
                &self.convolve,
                &[&scratch[(i + last) % scratch.len()]],
                &scratch[i % scratch.len()],
            );
        }
        constants(encoder, 0, &[matrix[0][0], f32::from(mirrored)]);
        if self.quality {
            constants(encoder, 1, &self.weights[7]);
            dispatch(
                encoder,
                &self.upscale,
                &[
                    &src[0],
                    &dst[0],
                    &scratch[0],
                    &scratch[1],
                    &scratch[2],
                    &scratch[3],
                    &scratch[4],
                    &scratch[5],
                ],
                &scratch[6],
            );
        } else {
            dispatch(encoder, &self.upscale, &[&src[0], &dst[0]], &scratch[last]);
        }
    }
}

fn weights(quality: bool) -> Option<Vec<Vec<half::f16>>> {
    let source = if quality {
        include_str!("../shaders/Anime4K_Upscale_CNN_x2_M.glsl")
    } else {
        include_str!("../shaders/Anime4K_Upscale_CNN_x2_S.glsl")
    };
    let mut layers = Vec::new();
    for body in source.split("vec4 hook() {").skip(1) {
        let Some((body, _)) = body.split_once("return result;") else {
            break;
        };
        let mut values = Vec::new();
        for line in body.lines().filter(|line| line.contains("result ")) {
            let (_, numbers) = line.split_once('(')?;
            let (numbers, _) = numbers.split_once(')')?;
            for number in numbers.split(',') {
                values.push(half::f16::from_f32(number.trim().parse::<f32>().ok()?));
            }
        }
        let count = match layers.len() {
            0 => 9,
            7 => 14,
            _ => 18,
        };
        if values.len() != count * 16 + 4 {
            return None;
        }
        layers.push(values);
    }
    (layers.len() == if quality { 8 } else { 4 }).then_some(layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use video_frame::macos::{Color, Hdr10, Matrix, Primaries, Range, Transfer};

    fn sample(hdr: bool) -> Arc<Frame> {
        pattern([32, 16], hdr, |x, _| if x < 16 { 48 } else { 192 })
    }

    fn pattern(size: [u32; 2], hdr: bool, luma: impl Fn(usize, usize) -> u8) -> Arc<Frame> {
        yuv_pattern(size, hdr, luma, |x| 112 + x as u8)
    }

    fn yuv_pattern(
        size: [u32; 2],
        hdr: bool,
        luma: impl Fn(usize, usize) -> u8,
        chroma: impl Fn(usize) -> u8,
    ) -> Arc<Frame> {
        let format = if hdr {
            kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
        } else {
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        };
        let pool = Pool::new(size, format).unwrap();
        let buffer = pool.allocate().unwrap().unwrap();
        let flags = CVPixelBufferLockFlags::empty();
        unsafe {
            assert_eq!(CVPixelBufferLockBaseAddress(&buffer, flags), kCVReturnSuccess);
            for plane in 0..2 {
                let stride = CVPixelBufferGetBytesPerRowOfPlane(&buffer, plane);
                let base = CVPixelBufferGetBaseAddressOfPlane(&buffer, plane).cast::<u8>();
                for row in 0..CVPixelBufferGetHeightOfPlane(&buffer, plane) {
                    for x in 0..size[0] as usize {
                        let value: u8 = if plane == 0 { luma(x, row) } else { chroma(x) };
                        let line = base.add(row * stride);
                        if hdr {
                            line.cast::<u16>()
                                .add(x)
                                .write((u16::from(value) * 4 + (x % 4) as u16) << 6);
                        } else {
                            line.add(x).write(value);
                        }
                    }
                }
            }
            assert_eq!(CVPixelBufferUnlockBaseAddress(&buffer, flags), kCVReturnSuccess);
        }
        let color = Color {
            primaries: if hdr { Primaries::Bt2020 } else { Primaries::Bt709 },
            matrix: if hdr { Matrix::Bt2020 } else { Matrix::Bt709 },
            transfer: if hdr { Transfer::Pq } else { Transfer::Bt1886 },
            range: Range::Limited,
            chroma_offset: [-0.5, 0.],
            hdr: Hdr10 {
                mastering_primaries: [0.; 8],
                min_luma: 0.005,
                max_luma: 1000.,
                max_cll: 900.,
                max_fall: 300.,
            },
        };
        Arc::new(Frame::new_yuv(buffer, color, 2.5, 7, Arc::default()).unwrap())
    }

    fn render(metal: &mut Metal, frame: &Arc<Frame>, filter: Filter, mirrored: bool) -> Arc<Frame> {
        let job = metal
            .submit(
                Source { frame: frame.clone(), dovi: None },
                filter,
                mirrored,
                Arc::default(),
                Wake::new(),
            )
            .unwrap()
            .unwrap();
        job.command.waitUntilCompleted();
        assert!(job.complete().unwrap());
        job.frame
    }

    fn plane_bytes(frame: &Frame, plane: usize) -> Vec<u8> {
        let buffer = frame.image_buffer();
        let flags = CVPixelBufferLockFlags::ReadOnly;
        let bytes = if frame.yuv().unwrap().planes == Planes::TenBit {
            2
        } else {
            1
        };
        let w = frame.size()[0] as usize * bytes;
        let h = CVPixelBufferGetHeightOfPlane(buffer, plane);
        let mut values = Vec::with_capacity(w * h);
        unsafe {
            assert_eq!(CVPixelBufferLockBaseAddress(buffer, flags), kCVReturnSuccess);
            let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane);
            let base = CVPixelBufferGetBaseAddressOfPlane(buffer, plane).cast::<u8>();
            for row in 0..h {
                values.extend_from_slice(std::slice::from_raw_parts(base.add(row * stride), w));
            }
            assert_eq!(CVPixelBufferUnlockBaseAddress(buffer, flags), kCVReturnSuccess);
        }
        values
    }

    #[test]
    fn dolby_vision_maps_segments_and_multivariate_curves_before_pq_output() {
        use super::super::corevideo::DolbyVision;

        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut metal = Metal::new().unwrap();
        let identity = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let mut mapping = DolbyVision {
            nonlinear: identity,
            linear: identity,
            ..Default::default()
        };
        let luma = &mut mapping.curves[0];
        luma.count = 3.;
        luma.pivots[..3].copy_from_slice(&[0., 0.5, 1.]);
        luma.segments[0].coeffs[1] = 0.1875;
        luma.segments[1].coeffs[2] = 1.;
        for curve in &mut mapping.curves[1..] {
            curve.count = 2.;
            curve.pivots[1] = 1.;
            curve.segments[0].order = 2.;
            curve.segments[0].coeffs[8] = 1.;
        }
        let source = Source { frame: sample(true), dovi: Some(Arc::new(mapping)) };
        let job = metal
            .submit(
                source,
                Filter::Transform { rotation: 0, tone_map: false },
                false,
                Arc::default(),
                Wake::new(),
            )
            .unwrap()
            .unwrap();
        job.command.waitUntilCompleted();
        assert!(job.complete().unwrap());
        let yuv = job.frame.yuv().unwrap();
        assert_eq!(yuv.color.transfer, Transfer::Pq);
        assert_eq!((yuv.pts, yuv.generation), (2.5, 7));
        assert_eq!(yuv.color.chroma_offset, [-0.5; 2]);
        let codes = |plane| {
            plane_bytes(&job.frame, plane)
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&bytes| u16::from_ne_bytes(bytes) >> 6)
                .collect::<Vec<_>>()
        };
        let y = codes(0);
        let uv = codes(1);
        for (x, expected) in [(0, 95), (16, 557)] {
            assert!(y[x].abs_diff(expected) <= 1);
            assert!(uv[x].abs_diff(512) <= 1);
            assert!(uv[x + 1].abs_diff(512) <= 1);
        }
    }

    #[test]
    fn apple_reconstruction_keeps_flat_areas_and_corrects_edge_brightness() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut metal = Metal::new().unwrap();
        let source = sample(false);
        let flat = pattern([64, 32], false, |_, _| 128);
        let output = render(&mut metal, &source, Filter::Apple(flat), false);
        let pixels = plane_bytes(&output, 0);
        assert_eq!(pixels.len(), 64 * 32);
        for row in pixels.as_chunks::<64>().0 {
            assert!(row[..31].iter().all(|&v| v == 48));
            assert!(row[31].abs_diff(68) <= 1);
            assert!(row[32].abs_diff(176) <= 1);
            assert!(row[33..].iter().all(|&v| v == 192));
        }
    }

    #[test]
    fn spatial_sampling_matches_pixel_centers_on_a_two_axis_ramp() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut metal = Metal::new().unwrap();
        let source = pattern([32, 16], false, |x, y| (24 + 3 * x + 5 * y) as u8);
        let result = render(&mut metal, &source, Filter::Spatial([48, 24]), false);
        let pixels = plane_bytes(&result, 0);
        let center = |i: usize| (i as f32 + 0.5) / 1.5 - 0.5;
        for y in 3..21 {
            for x in 3..45 {
                let expected = (24. + 3. * center(x) + 5. * center(y)).round() as u8;
                assert!(pixels[y * 48 + x].abs_diff(expected) <= 1, "at {x},{y}");
            }
        }
    }

    #[test]
    fn mirror_preserves_chroma_siting_hdr_and_timing() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut metal = Metal::new().unwrap();
        for hdr in [false, true] {
            let source = sample(hdr);
            let result =
                render(&mut metal, &source, Filter::Transform { rotation: 0, tone_map: false }, true);
            let yuv = result.yuv().unwrap();
            assert_eq!(yuv.color.chroma_offset, [0.5, 0.]);
            assert_eq!((yuv.pts, yuv.generation), (2.5, 7));
            assert_eq!(yuv.color.hdr.max_cll, 900.);
            assert_eq!(yuv.color.transfer, source.yuv().unwrap().color.transfer);
            let mut expected = source.capture().unwrap().into_bgra();
            image::imageops::flip_horizontal_in_place(&mut expected);
            assert_eq!(result.capture().unwrap().into_bgra(), expected);
        }
    }

    #[test]
    fn anime_chroma_tracks_correlated_luma_edges() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut metal = Metal::new().unwrap();
        let edge = |x| if x < 16 { 64 } else { 192 };
        let source = yuv_pattern([32, 16], false, |x, _| edge(x), edge);
        for quality in [false, true] {
            let output = render(&mut metal, &source, Filter::Anime4k { quality }, false);
            let uv = plane_bytes(&output, 1);
            for row in uv.as_chunks::<64>().0 {
                assert!(row[30] < 90 && row[32] > 170, "{:?}", &row[28..36]);
            }
        }
    }

    #[test]
    fn both_networks_preserve_edge_direction_and_mirror_the_enhanced_result() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut metal = Metal::new().unwrap();
        let source = sample(false);
        let mut previous = None;
        for quality in [false, true] {
            let output = render(&mut metal, &source, Filter::Anime4k { quality }, false);
            assert_eq!(output.size(), [64, 32]);
            let mut pixels = output.capture().unwrap().into_bgra();
            assert!(pixels[(12, 8)][1] < 80 && pixels[(50, 8)][1] > 160);
            assert_ne!(previous.as_ref(), Some(&pixels));
            previous = Some(pixels.clone());
            image::imageops::flip_horizontal_in_place(&mut pixels);
            let mirror = render(&mut metal, &source, Filter::Anime4k { quality }, true);
            assert_eq!(mirror.capture().unwrap().into_bgra(), pixels);
        }
    }

    #[test]
    fn spatial_scaling_preserves_edge_direction_and_mirrors_the_scaled_frame() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut metal = Metal::new().unwrap();
        let source = sample(false);
        let output = render(&mut metal, &source, Filter::Spatial([48, 24]), false);
        assert_eq!(output.size(), [48, 24]);
        let mut expected = output.capture().unwrap().into_bgra();
        assert!(expected[(8, 8)][1] < 80 && expected[(40, 8)][1] > 160);
        image::imageops::flip_horizontal_in_place(&mut expected);
        let mirror = render(&mut metal, &source, Filter::Spatial([48, 24]), true);
        assert_eq!(mirror.capture().unwrap().into_bgra(), expected);
    }

    #[test]
    fn transform_rotates_both_planes_and_converts_pq_to_sdr() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut metal = Metal::new().unwrap();
        let source = sample(false);
        for rotation in [90, 180, 270] {
            for mirrored in [false, true] {
                let output = render(
                    &mut metal,
                    &source,
                    Filter::Transform { rotation, tone_map: false },
                    mirrored,
                );
                for plane in [0, 1] {
                    let w = 32 >> plane;
                    let h = 16 >> plane;
                    let stride = 1 << plane;
                    let input = plane_bytes(&source, plane);
                    let result = plane_bytes(&output, plane);
                    for y in 0..h {
                        for x in 0..w {
                            let (mut u, v, width) = match rotation {
                                90 => (h - 1 - y, x, h),
                                180 => (w - 1 - x, h - 1 - y, w),
                                _ => (y, w - 1 - x, h),
                            };
                            if mirrored {
                                u = width - 1 - u;
                            }
                            let i = (y * w + x) * stride;
                            let j = (v * width + u) * stride;
                            assert_eq!(&input[i..i + stride], &result[j..j + stride]);
                        }
                    }
                }
            }
        }
        let source = sample(true);
        let output =
            render(&mut metal, &source, Filter::Transform { rotation: 90, tone_map: true }, false);
        assert_eq!(output.yuv().unwrap().color.transfer, Transfer::Bt1886);
        assert_eq!(output.yuv().unwrap().color.primaries, Primaries::Bt709);
        let image = output.capture().unwrap().into_bgra();
        assert!(image[(4, 4)][1] < image[(4, 28)][1]);
    }

    #[test]
    fn general_models_preserve_edges_and_mirror_the_scaled_frame() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut metal = Metal::new().unwrap();
        let source = sample(false);
        for quality in [false, true] {
            let output = render(&mut metal, &source, Filter::General { quality }, false);
            assert_eq!(output.size(), [64, 32]);
            let mut expected = output.capture().unwrap().into_bgra();
            assert!(expected[(8, 8)][1] < 80 && expected[(48, 8)][1] > 160);
            image::imageops::flip_horizontal_in_place(&mut expected);
            let mirror = render(&mut metal, &source, Filter::General { quality }, true);
            assert_eq!(mirror.capture().unwrap().into_bgra(), expected);
        }
    }

    #[test]
    fn pool_applies_backpressure_until_a_consumer_releases_a_frame() {
        let pool = Pool::new([32, 16], kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange).unwrap();
        let mut held: Vec<_> = (0..3).map(|_| pool.allocate().unwrap().unwrap()).collect();
        assert!(pool.allocate().unwrap().is_none());
        held.pop();
        assert!(pool.allocate().unwrap().is_some());
    }
}
