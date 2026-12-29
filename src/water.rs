//! The river shader, wrapped as an iced widget.

use iced::widget::shader::{self, Viewport};
use iced::{Rectangle, mouse, wgpu};

use crate::meter::{COLUMNS, Curve, db_to_unit};
use crate::rack::{MAX_STAGES, Rack, Stage};
use crate::{meter, rack};
use sluice_dsp::Effect;

const SOURCE: &str = include_str!("water.wgsl");
/// Floats ahead of the chambers in the shader's `Uniforms`.
const HEADER: usize = 12;
/// Floats ahead of the curves in the shader's `Chamber`.
const CHAMBER_HEADER: usize = 12;
const CHAMBER_FLOATS: usize = CHAMBER_HEADER + 3 * COLUMNS;
const UNIFORM_FLOATS: usize = HEADER + MAX_STAGES * CHAMBER_FLOATS;

/// Draws the whole chain in one pass.
pub struct Water<'a> {
    pub rack: &'a Rack,
    pub time: f32,
}

impl<Message> shader::Program<Message> for Water<'_> {
    type State = ();
    type Primitive = Frame;

    fn draw(&self, _state: &(), cursor: mouse::Cursor, bounds: Rectangle) -> Frame {
        let pointer = cursor
            .position_in(bounds)
            .map_or([-1e4, -1e4], |p| [p.x, p.y]);
        // Drawn in order, so the one being carried goes last.
        let carried = |stage: &&Stage| self.rack.dragged == Some(stage.id);
        let resting = self.rack.stages.iter().filter(|stage| !carried(stage));
        let chambers = resting
            .chain(self.rack.stages.iter().filter(carried))
            .map(|stage| Chamber::new(self.rack, stage))
            .collect();
        Frame {
            time: self.time,
            gate: self.rack.gate,
            pointer,
            level_in: db_to_unit(self.rack.input_db).clamp(0.0, 1.0),
            level_out: db_to_unit(self.rack.output_db).clamp(0.0, 1.0),
            chambers,
        }
    }
}

#[derive(Debug)]
struct Chamber {
    /// Left, top, width and height in logical pixels.
    rect: [f32; 4],
    /// The rest of the shader's `Chamber`, up to the curves.
    look: [f32; CHAMBER_HEADER - 4],
    curves: [Curve; 3],
}

impl Chamber {
    fn new(rack: &Rack, stage: &Stage) -> Self {
        let rect = rack.rect(stage);
        let kind = match stage.kind() {
            rack::Kind::Equaliser => 0.0,
            rack::Kind::Compressor => 1.0,
            rack::Kind::Limiter => 2.0,
        };
        let ceiling = match &stage.slot.effect {
            Effect::Limiter(limiter) => db_to_unit(limiter.settings.ceiling_db),
            _ => 0.0,
        };
        let unit = |db: f32| db_to_unit(db).clamp(0.0, 1.0);
        let last = (COLUMNS - 1) as f32;
        let (span, offset, curves) = match &stage.meter.picture {
            meter::Picture::Spectra { before, after } => {
                let curves = [*before.levels(), *after.levels(), [0.0; COLUMNS]];
                (last, 0.0, curves)
            }
            meter::Picture::Levels(levels) => {
                let curves = [
                    levels.before.columns().map(unit),
                    levels.after.columns().map(unit),
                    levels
                        .reduction
                        .columns()
                        .map(|db| db / (meter::TOP_DB - meter::BOTTOM_DB)),
                ];
                (last - 1.0, levels.phase(), curves)
            }
        };
        let lift = f32::from(u8::from(rack.dragged == Some(stage.id)));
        Self {
            rect: [rect.x, rect.y, rect.width, rect.height],
            look: [
                kind,
                stage.alive,
                lift,
                ceiling,
                span,
                offset,
                db_to_unit(0.0),
                0.0,
            ],
            curves,
        }
    }
}

#[derive(Debug)]
pub struct Frame {
    time: f32,
    gate: f32,
    pointer: [f32; 2],
    level_in: f32,
    level_out: f32,
    chambers: Vec<Chamber>,
}

impl Frame {
    fn uniforms(&self, size: [f32; 2], scale: f32, srgb_target: bool) -> Vec<f32> {
        let mut data = Vec::with_capacity(UNIFORM_FLOATS);
        data.extend([
            size[0],
            size[1],
            self.time,
            self.gate,
            self.pointer[0] * scale,
            self.pointer[1] * scale,
            scale,
            self.chambers.len() as f32,
            self.level_in,
            self.level_out,
            f32::from(u8::from(srgb_target)),
            0.0,
        ]);
        for chamber in &self.chambers {
            data.extend(chamber.rect.map(|x| x * scale));
            data.extend(chamber.look);
            data.extend(chamber.curves.as_flattened());
        }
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
        let data = self.uniforms(size, scale, pipeline.srgb_target);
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
            size: 4 * UNIFORM_FLOATS as u64,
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

        let span = |wanted: &str| {
            module
                .types
                .iter()
                .find_map(|(_, ty)| match &ty.inner {
                    naga::TypeInner::Struct { span, .. } if ty.name.as_deref() == Some(wanted) => {
                        Some(*span as usize)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("shader should declare {wanted}"))
        };
        assert_eq!(span("Chamber"), 4 * CHAMBER_FLOATS);
        assert_eq!(span("Uniforms"), 4 * UNIFORM_FLOATS);
        // The least a graphics card may offer.
        const { assert!(4 * UNIFORM_FLOATS <= 16_384) };
    }

    #[test]
    fn a_full_chain_fits_the_uniforms() {
        let mut rack = Rack::new();
        while !rack.is_full() {
            rack.add(0, rack::Kind::Limiter);
        }
        let water = Water {
            rack: &rack,
            time: 0.0,
        };
        let frame = shader::Program::<()>::draw(
            &water,
            &(),
            mouse::Cursor::Unavailable,
            Rectangle::default(),
        );
        assert_eq!(frame.uniforms([1.0; 2], 1.0, false).len(), UNIFORM_FLOATS);
    }
}
