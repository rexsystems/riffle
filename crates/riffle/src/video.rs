//! Draws decoded pictures: YUV planes go to the GPU as they are, a shader turns
//! them into colors.

use anyhow::{Result, bail};
use riffle_media::{AVColorRange, AVColorSpace, AVPixelFormat, Frame};

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    rows: [[f32; 4]; 3],
    size: [f32; 2],
    mode: [f32; 2],
}

struct Planes {
    textures: Vec<wgpu::Texture>,
    bind: wgpu::BindGroup,
    size: (u32, u32),
    planar: bool,
    rows: [[f32; 4]; 3],
}

pub struct Video {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    planes: Option<Planes>,
}

/// Rows of the matrix from YUV texture values to RGB.
fn matrix(kr: f32, kb: f32, full: bool) -> [[f32; 4]; 3] {
    let kg = 1.0 - kr - kb;
    // Limited range keeps headroom around 16..235 and 16..240.
    let (ys, cs, y0) = if full { (1.0, 1.0, 0.0) } else { (255.0 / 219.0, 255.0 / 224.0, 16.0 / 255.0) };
    let mid = 128.0 / 255.0;
    let row = |u: f32, v: f32| [ys, u * cs, v * cs, -y0 * ys - mid * (u + v) * cs];
    [
        row(0.0, 2.0 * (1.0 - kr)),
        row(-2.0 * (1.0 - kb) * kb / kg, -2.0 * (1.0 - kr) * kr / kg),
        row(2.0 * (1.0 - kb), 0.0),
    ]
}

fn matrix_for(frame: &Frame) -> [[f32; 4]; 3] {
    let r = frame.raw();
    let full = r.color_range == AVColorRange::AVCOL_RANGE_JPEG;
    match r.colorspace {
        AVColorSpace::AVCOL_SPC_BT470BG | AVColorSpace::AVCOL_SPC_SMPTE170M => matrix(0.299, 0.114, full),
        AVColorSpace::AVCOL_SPC_BT2020_NCL => matrix(0.2627, 0.0593, full),
        _ => matrix(0.2126, 0.0722, full),
    }
}

/// Size of the picture inside the window, as a share of it, keeping its shape.
pub fn fit(picture: (u32, u32), window: (u32, u32)) -> (f32, f32) {
    let p = picture.0.max(1) as f32 / picture.1.max(1) as f32;
    let w = window.0.max(1) as f32 / window.1.max(1) as f32;
    if p > w { (1.0, w / p) } else { (p / w, 1.0) }
}

impl Video {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("video.wgsl"));
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                texture(1),
                texture(2),
                texture(3),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vertex"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video"),
            size: size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { pipeline, layout, sampler, params, planes: None }
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        self.planes.as_ref().map(|p| p.size)
    }

    pub fn clear(&mut self) {
        self.planes = None;
    }

    fn allocate(&mut self, device: &wgpu::Device, size: (u32, u32), planar: bool) -> &mut Planes {
        let fresh = self.planes.as_ref().is_none_or(|p| (p.size, p.planar) != (size, planar));
        if fresh {
            use wgpu::TextureFormat::{R8Unorm, Rg8Unorm};
            let half = (size.0.div_ceil(2), size.1.div_ceil(2));
            let kinds = if planar { vec![(size, R8Unorm), (half, R8Unorm), (half, R8Unorm)] } else { vec![(size, R8Unorm), (half, Rg8Unorm)] };
            let textures: Vec<_> = kinds
                .into_iter()
                .map(|((width, height), format)| {
                    device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("video plane"),
                        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    })
                })
                .collect();
            let views: Vec<_> = textures.iter().map(|t| t.create_view(&Default::default())).collect();
            let last = views.len() - 1;
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.params.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&views[0]) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&views[1]) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&views[last]) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            self.planes = None;
            return self.planes.insert(Planes { textures, bind, size, planar, rows: [[0.0; 4]; 3] });
        }
        self.planes.as_mut().expect("checked above")
    }

    /// Copies a new picture to the GPU.
    pub fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, frame: &Frame) -> Result<()> {
        let planar = if frame.is(AVPixelFormat::AV_PIX_FMT_NV12) {
            false
        } else if frame.is(AVPixelFormat::AV_PIX_FMT_YUV420P) || frame.is(AVPixelFormat::AV_PIX_FMT_YUVJ420P) {
            true
        } else {
            bail!("the video uses pixel format {}, which Riffle can't draw", frame.raw().format);
        };
        let (w, h) = (frame.width(), frame.height());
        let rows = matrix_for(frame);
        let planes = self.allocate(device, (w, h), planar);
        planes.rows = rows;
        for (i, texture) in planes.textures.iter().enumerate() {
            let size = texture.size();
            queue.write_texture(
                texture.as_image_copy(),
                frame.plane(i, size.height as usize),
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(frame.stride(i) as u32), rows_per_image: None },
                size,
            );
        }
        Ok(())
    }

    /// Prepares drawing into a window of this size. `light` below 1 dims.
    pub fn prepare(&self, queue: &wgpu::Queue, window: (u32, u32), light: f32) {
        if let Some(p) = &self.planes {
            let (x, y) = fit(p.size, window);
            let params = Params { rows: p.rows, size: [x, y], mode: [p.planar as u32 as f32, light] };
            queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        }
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass) {
        if let Some(p) = &self.planes {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &p.bind, &[]);
            pass.draw(0..4, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(m: [[f32; 4]; 3], yuv: [f32; 3]) -> [i32; 3] {
        let t = yuv.map(|v| v / 255.0);
        m.map(|r| ((r[0] * t[0] + r[1] * t[1] + r[2] * t[2] + r[3]) * 255.0).round() as i32)
    }

    #[test]
    fn known_colors() {
        // Values from the BT.709 and BT.601 definitions.
        let bt709 = matrix(0.2126, 0.0722, false);
        assert_eq!(rgb(bt709, [235.0, 128.0, 128.0]), [255, 255, 255]);
        assert_eq!(rgb(bt709, [16.0, 128.0, 128.0]), [0, 0, 0]);
        let red = rgb(bt709, [63.0, 102.0, 240.0]);
        assert!((red[0] - 255).abs() <= 2 && red[1].abs() <= 2 && red[2].abs() <= 2, "{red:?}");
        let blue = rgb(matrix(0.299, 0.114, false), [41.0, 240.0, 110.0]);
        assert!(blue[0].abs() <= 2 && blue[1].abs() <= 2 && (blue[2] - 255).abs() <= 2, "{blue:?}");
    }

    #[test]
    fn keeps_the_shape() {
        assert_eq!(fit((1920, 1080), (1280, 720)), (1.0, 1.0));
        assert_eq!(fit((1920, 1080), (1080, 1080)).0, 1.0);
        assert!((fit((1000, 1000), (2000, 1000)).0 - 0.5).abs() < 1e-6);
    }
}
