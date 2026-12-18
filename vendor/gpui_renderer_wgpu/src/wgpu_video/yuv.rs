use super::{VideoCompletions, VideoTexture, VulkanVideo};
use std::sync::{Arc, Weak};
use anyhow::{ensure, Context as _, Result};
use video_frame::{
    ImportFeedback, VideoRange,
    linux::{Decoded, Source, Tone},
    yuv::{Planes, HdrToSdr, HDR_LUT_EDGE},
};
use wgpu::{TextureFormat as F, Texture, Queue, Device};

pub(super) struct Converter {
    owner: Weak<ImportFeedback>,
    textures: [Texture; 2],
    key: Key,
    pipeline: wgpu::RenderPipeline,
    params: wgpu::Buffer,
    group: wgpu::BindGroup,
}

#[derive(PartialEq, Eq)]
pub(super) struct Key {
    size: [u32; 2],
    planes: Option<Planes>,
    range: VideoRange,
    map: Option<HdrToSdr>,
}

impl Key {
    pub(super) fn decoded(f: &Decoded) -> Self {
        Self {
            size: f.size,
            planes: Some(f.yuv.planes),
            range: f.range,
            map: f.tone.as_ref().map(|t| t.map),
        }
    }
    pub(super) fn processed(f: &video_frame::linux::Frame) -> Self {
        Self {
            size: [f.buffer.width, f.buffer.height],
            planes: None,
            range: f.range,
            map: f.tone.as_ref().map(|t| t.map),
        }
    }
}

fn texture(device: &Device, format: F, width: u32, height: u32, depth: Option<u32>) -> Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("decoded video"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: depth.unwrap_or(1),
        },
        dimension: if depth.is_some() {
            wgpu::TextureDimension::D3
        } else {
            wgpu::TextureDimension::D2
        },
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | if format == F::Rgb10a2Unorm {
                wgpu::TextureUsages::RENDER_ATTACHMENT
            } else {
                wgpu::TextureUsages::empty()
            },
        mip_level_count: 1,
        sample_count: 1,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn write(queue: &Queue, texture: &Texture, data: &[u8], stride: u32) {
    queue.write_texture(
        texture.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(stride),
            rows_per_image: Some(texture.height()),
        },
        texture.size(),
    );
}

impl Converter {
    pub(super) fn live(&self) -> bool {
        self.owner.strong_count() > 0
    }
    pub(super) fn matches(&self, owner: &Arc<ImportFeedback>, key: &Key) -> bool {
        self.owner.ptr_eq(&Arc::downgrade(owner)) && &self.key == key
    }

    pub(super) fn new(
        device: &Device,
        queue: &Queue,
        owner: &Arc<ImportFeedback>,
        key: Key,
        tone: Option<&Tone>,
        format: F,
    ) -> Result<Self> {
        let [width, height] = key.size;
        ensure!(
            key.size
                .iter()
                .all(|d| (1..=device.limits().max_texture_dimension_2d).contains(d)),
            "原始视频尺寸超限"
        );
        let textures = if let Some(planes) = key.planes {
            let formats = match planes {
                Planes::EightBit => [F::R8Unorm, F::Rg8Unorm],
                Planes::TenBit => {
                    ensure!(
                        device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
                        "设备不支持 P010 采样"
                    );
                    [F::R16Unorm, F::Rg16Unorm]
                }
            };
            let textures = [
                texture(device, formats[0], width, height, None),
                texture(device, formats[1], width.div_ceil(2), height.div_ceil(2), None),
            ];
            {
                for t in &textures {
                    let stride =
                        t.width() * t.format().block_copy_size(None).context("无效的视频平面格式")?;
                    write(queue, t, &vec![0; stride as usize * t.height() as usize], stride);
                }
            }
            textures
        } else {
            let t = texture(device, F::Rgb10a2Unorm, width, height, None);
            [t.clone(), t]
        };
        let map = key.map;
        let edge = if map.is_some() { HDR_LUT_EDGE as u32 } else { 1 };
        let lut = texture(device, F::Rgba8Unorm, edge, edge, Some(edge));
        if let Some(tone) = tone {
            write(queue, &lut, &tone.lut, edge * 4);
        }
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("YUV"),
            source: wgpu::ShaderSource::Wgsl(include_str!("yuv.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("YUV"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vertex"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fragment"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("YUV conversion"),
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let views = [&textures[0], &textures[1], &lut].map(|t| t.create_view(&Default::default()));
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("YUV"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&views[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&views[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&views[2]),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry { binding: 4, resource: params.as_entire_binding() },
            ],
        });
        Ok(Self {
            owner: Arc::downgrade(owner),
            textures,
            key,
            pipeline,
            params,
            group,
        })
    }

    pub(super) fn render(
        &self,
        backend: &mut VulkanVideo,
        queue: &Queue,
        dest: &VideoTexture,
        f: Arc<Decoded>,
        completions: &VideoCompletions,
    ) -> Result<()> {
        match f.source.planes().context("视频平面不可用")? {
            Source::Vaapi(planes) => {
                backend.copy_planes(queue, planes, &self.textures, f.clone(), completions)?
            }
            Source::Software(planes) => {
                for (p, t) in planes.iter().zip(&self.textures) {
                    write(queue, t, p.data, p.stride as u32);
                }
            }
        }
        let [r, g, b] = f.yuv.conversion();
        let [dx, dy] = f.yuv.color.chroma_offset;
        let [w, h] = f.output.map(|v| v as f32);
        let options = [
            dx / f.size[0] as f32,
            dy / f.size[1] as f32,
            if f.mirrored { -w } else { w },
            h,
        ];
        self.draw(backend, queue, dest, [r, g, b, options])
    }

    pub(super) fn processed(
        &self,
        backend: &mut VulkanVideo,
        queue: &Queue,
        dest: &VideoTexture,
        gpu_use: video_frame::linux::GpuUse,
        completions: &VideoCompletions,
    ) -> Result<()> {
        let texture = self.textures[0].clone();
        let view = texture.create_view(&Default::default());
        let temp = VideoTexture { texture, view, initialized: false };
        let device = backend.device().clone();
        backend.copy_frame(&device, queue, &temp, gpu_use, completions)?;
        self.draw(backend, queue, dest, [[0.; 4]; 4])
    }

    fn draw(
        &self,
        backend: &VulkanVideo,
        queue: &Queue,
        dest: &VideoTexture,
        params: [[f32; 4]; 4],
    ) -> Result<()> {
        queue.write_buffer(&self.params, 0, bytemuck::cast_slice(&params));
        let mut encoder = backend.device().create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("YUV"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &dest.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]).context("提交视频色彩转换失败")?;
        Ok(())
    }
}
