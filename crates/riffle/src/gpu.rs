//! The window's surface, with egui and the video on it.

use crate::video::Video;
use anyhow::{Context, Result, anyhow};
use std::sync::Arc;
use winit::{dpi::PhysicalSize, window::Window};

pub struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    modes: Vec<wgpu::PresentMode>,
    egui: egui_wgpu::Renderer,
    pub video: Video,
}

/// What one redraw shows.
pub struct Scene<'a> {
    pub background: egui::Color32,
    /// Brightness of the video, `None` to leave it out.
    pub video: Option<f32>,
    pub ui: Option<(&'a egui::Context, egui::FullOutput)>,
}

impl Gpu {
    pub fn new(window: Arc<Window>) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(window.clone())));
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            // Showing video is light work; laptops should stay cool.
            power_preference: wgpu::PowerPreference::LowPower,
            ..Default::default()
        }))
        .context("no graphics driver that can draw a window")?;
        log::info!("drawing with {} ({})", adapter.get_info().name, adapter.get_info().backend);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("riffle"),
            required_limits: wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))?;
        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        let mut config =
            surface.get_default_config(&adapter, size.width.max(1), size.height.max(1)).context("the window can't be drawn to")?;
        // The shaders write finished sRGB values.
        use wgpu::TextureFormat::{Bgra8Unorm, Rgba8Unorm};
        config.format = [Bgra8Unorm, Rgba8Unorm].into_iter().find(|f| caps.formats.contains(f)).unwrap_or(config.format);
        config.desired_maximum_frame_latency = 1;
        config.present_mode = wgpu::PresentMode::AutoVsync;
        surface.configure(&device, &config);
        let egui = egui_wgpu::Renderer::new(&device, config.format, Default::default());
        let video = Video::new(&device, config.format);
        Ok(Self { surface, device, queue, config, modes: caps.present_modes, egui, video })
    }

    pub fn max_texture_side(&self) -> usize {
        self.device.limits().max_texture_dimension_2d as usize
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width > 0 && size.height > 0 {
            (self.config.width, self.config.height) = (size.width, size.height);
            self.surface.configure(&self.device, &self.config);
        }
    }

    /// Without vsync a picture is shown the moment it is ready.
    pub fn set_vsync(&mut self, on: bool) {
        use wgpu::PresentMode::{AutoVsync, Immediate, Mailbox};
        // Mailbox has no tearing and hardly any delay, where it exists.
        let mode = if on { AutoVsync } else { [Mailbox, Immediate].into_iter().find(|m| self.modes.contains(m)).unwrap_or(AutoVsync) };
        if self.config.present_mode != mode {
            log::debug!("present mode {mode:?}");
            self.config.present_mode = mode;
            self.surface.configure(&self.device, &self.config);
        }
    }

    pub fn upload(&mut self, frame: &riffle_media::Frame) -> Result<()> {
        self.video.upload(&self.device, &self.queue, frame)
    }

    pub fn draw(&mut self, window: &Window, scene: Scene) -> Result<()> {
        use wgpu::CurrentSurfaceTexture as T;
        // egui's texture changes have to be applied even if nothing is drawn.
        let ui = scene.ui.map(|(ctx, mut out)| {
            for (id, deltas) in &out.textures_delta.set {
                for delta in deltas {
                    self.egui.update_texture(&self.device, &self.queue, *id, delta);
                }
            }
            let free = out.textures_delta.free.clone();
            out.textures_delta.clear();
            (ctx.tessellate(out.shapes, out.pixels_per_point), out.pixels_per_point, free)
        });
        let target = match self.surface.get_current_texture() {
            T::Success(t) => t,
            T::Suboptimal(t) => t,
            T::Timeout | T::Occluded => return Ok(()),
            T::Outdated | T::Lost => {
                self.surface.configure(&self.device, &self.config);
                window.request_redraw();
                return Ok(());
            }
            T::Validation => return Err(anyhow!("the graphics driver refused to draw")),
        };
        let view = target.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let size = (self.config.width, self.config.height);
        let mut extra = vec![];
        let screen = ui.as_ref().map(|(jobs, ppp, _)| {
            let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: size.into(), pixels_per_point: *ppp };
            extra = self.egui.update_buffers(&self.device, &self.queue, &mut encoder, jobs, &screen);
            screen
        });
        if let Some(light) = scene.video {
            self.video.prepare(&self.queue, size, light);
        }
        {
            // Finished sRGB values again, like everything else here.
            let [r, g, b, _] = scene.background.to_array().map(|v| v as f64 / 255.0);
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("window"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            if scene.video.is_some() {
                self.video.draw(&mut pass);
            }
            if let (Some((jobs, ..)), Some(screen)) = (&ui, &screen) {
                self.egui.render(&mut pass, jobs, screen);
            }
        }
        self.queue.submit(extra.into_iter().chain([encoder.finish()]));
        window.pre_present_notify();
        self.queue.present(target);
        for id in ui.into_iter().flat_map(|u| u.2) {
            self.egui.free_texture(&id);
        }
        Ok(())
    }
}
