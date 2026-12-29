//! The water shader, wrapped as an iced widget.

use iced::widget::shader::{self, Viewport};
use iced::{Rectangle, mouse, wgpu};

use crate::signal::BINS;

const SOURCE: &str = include_str!("water.wgsl");
/// Floats ahead of the bins in the shader's `Uniforms`.
const HEADER: usize = 8;
const UNIFORM_FLOATS: usize = HEADER + BINS;

/// What the shader needs to know about one frame.
#[derive(Debug, Clone)]
pub struct Water {
    pub time: f32,
    /// 0 is shut (still water), 1 is open.
    pub gate: f32,
    pub loudness: f32,
    pub levels: [f32; BINS],
}

impl<Message> shader::Program<Message> for Water {
    type State = ();
    type Primitive = Frame;

    fn draw(&self, _state: &(), cursor: mouse::Cursor, bounds: Rectangle) -> Frame {
        let pointer = cursor
            .position_in(bounds)
            .map_or([-1.0, -1.0], |p| [p.x / bounds.width, p.y / bounds.height]);
        Frame {
            water: self.clone(),
            pointer,
        }
    }
}

#[derive(Debug)]
pub struct Frame {
    water: Water,
    pointer: [f32; 2],
}

impl Frame {
    fn uniforms(&self, size: [f32; 2], srgb_target: bool) -> [f32; UNIFORM_FLOATS] {
        let mut data = [0.0; UNIFORM_FLOATS];
        data[..HEADER].copy_from_slice(&[
            size[0],
            size[1],
            self.water.time,
            self.water.gate,
            self.pointer[0],
            self.pointer[1],
            self.water.loudness,
            f32::from(u8::from(srgb_target)),
        ]);
        data[HEADER..].copy_from_slice(&self.water.levels);
        data
    }
}

impl shader::Primitive for Frame {
    type Pipeline = Pipeline;

    fn prepare(
        &self,
        pipeline: &mut Pipeline,
        _device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let scale = viewport.scale_factor();
        let size = [bounds.width * scale, bounds.height * scale];
        let data = self.uniforms(size, pipeline.srgb_target);
        queue.write_buffer(&pipeline.uniforms, 0, bytemuck::cast_slice(&data));
    }

    fn draw(&self, pipeline: &Pipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        pass.set_pipeline(&pipeline.render);
        pass.set_bind_group(0, &pipeline.bind_group, &[]);
        pass.draw(0..3, 0..1);
        true
    }
}

pub struct Pipeline {
    render: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    srgb_target: bool,
}

impl shader::Pipeline for Pipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("water"),
            source: wgpu::ShaderSource::Wgsl(SOURCE.into()),
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("water uniforms"),
            size: size_of::<[f32; UNIFORM_FLOATS]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let render = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("water"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            multiview: None,
            cache: None,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("water"),
            layout: &render.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });

        Self {
            render,
            uniforms,
            bind_group,
            srgb_target: format.is_srgb(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches shader errors, and Rust/WGSL layout drift, without needing a GPU.
    #[test]
    fn shader_is_valid_and_matches_the_uniform_layout() {
        let module = naga::front::wgsl::parse_str(SOURCE)
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(SOURCE)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .expect("shader should validate");

        let span = module
            .types
            .iter()
            .find_map(|(_, ty)| match &ty.inner {
                naga::TypeInner::Struct { span, .. } if ty.name.as_deref() == Some("Uniforms") => {
                    Some(*span as usize)
                }
                _ => None,
            })
            .expect("shader should declare Uniforms");
        assert_eq!(span, size_of::<[f32; UNIFORM_FLOATS]>());
    }
}
