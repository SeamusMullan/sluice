//! The two streams that sound passes through.
//!
//! Programs play into the first, which looks like a device. When its data
//! arrives, the audio thread runs the effects and then triggers the second,
//! which plays on a real device, all within the same cycle.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use pipewire as pw;
use pw::core::CoreRc;
use pw::properties::properties;
use pw::spa::param::ParamType;
use pw::spa::pod::Pod;
use pw::spa::utils::Direction;
use pw::stream::{Stream, StreamFlags, StreamListener, StreamRc, StreamState};
use rtrb::{Consumer, Producer, RingBuffer};
use sluice_dsp::Frame;
use sluice_platform::{AudioProcessor, SINK_NAME};

use crate::graph::Own;
use crate::params::{self, Latency};
use crate::session::{Note, Notes};

/// More than PipeWire ever handles in one cycle (8192 frames by default).
const MOST_FRAMES: usize = 65_536;
/// Frames run through the effects at a time.
const CHUNK: usize = 256;
const FRAME_BYTES: usize = size_of::<Frame>();

pub struct Streams {
    capture_listener: Option<StreamListener<()>>,
    playback_listener: Option<StreamListener<()>>,
    capture: StreamRc,
    playback: StreamRc,
    /// Cycles in which the device wanted more than there was.
    pub short: Arc<AtomicU32>,
}

impl Streams {
    pub fn new(core: &CoreRc, audio: AudioProcessor, notes: &Notes) -> Result<Self, pw::Error> {
        let group = format!("sluice-{}", std::process::id());
        let capture = StreamRc::new(
            core.clone(),
            "Sluice",
            properties! {
                *pw::keys::MEDIA_TYPE => "Audio",
                *pw::keys::MEDIA_CLASS => "Audio/Sink",
                *pw::keys::NODE_NAME => SINK_NAME,
                *pw::keys::NODE_DESCRIPTION => "Sluice",
                *pw::keys::NODE_VIRTUAL => "true",
                *pw::keys::NODE_GROUP => group.as_str(),
                *pw::keys::NODE_LINK_GROUP => group.as_str(),
                // Below every real device, so that it only becomes the default
                // when someone asks for it.
                *pw::keys::PRIORITY_SESSION => "-1",
            },
        )?;
        let playback = StreamRc::new(
            core.clone(),
            "Sluice",
            properties! {
                *pw::keys::MEDIA_TYPE => "Audio",
                *pw::keys::MEDIA_CATEGORY => "Playback",
                *pw::keys::NODE_NAME => "sluice-output",
                *pw::keys::NODE_DESCRIPTION => "Sluice output",
                *pw::keys::NODE_VIRTUAL => "true",
                *pw::keys::NODE_GROUP => group.as_str(),
                *pw::keys::NODE_LINK_GROUP => group.as_str(),
                // Lets the device sleep while nothing plays into Sluice.
                *pw::keys::NODE_PASSIVE => "true",
                // Sluice says where to play. An old choice must not come back.
                "state.restore-target" => "false",
            },
        )?;

        let (sound_in, sound_out) = RingBuffer::new(2 * MOST_FRAMES);
        let short = Arc::new(AtomicU32::new(0));

        let playback_listener = playback
            .add_local_listener()
            .state_changed(on_state("output", notes))
            .param_changed(on_param(Direction::Input, notes))
            .process(play(sound_out, short.clone()))
            .register()?;
        let capture_listener = capture
            .add_local_listener()
            .state_changed(on_state("input", notes))
            .param_changed(on_param(Direction::Output, notes))
            .process(run(audio, sound_in, playback.clone()))
            .register()?;

        let streams = Self {
            capture_listener: Some(capture_listener),
            playback_listener: Some(playback_listener),
            capture,
            playback,
            short,
        };
        let format = params::stereo();
        let format = Pod::from_bytes(&format).ok_or(pw::Error::CreationFailed)?;
        let flags = StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
        streams
            .capture
            .connect(Direction::Input, None, flags, &mut [format])?;
        streams.playback.connect(
            Direction::Output,
            None,
            flags | StreamFlags::AUTOCONNECT | StreamFlags::TRIGGER,
            &mut [format],
        )?;
        Ok(streams)
    }

    /// The two nodes, once the server has given them IDs.
    pub fn own(&self) -> Option<Own> {
        let id = |stream: &Stream| Some(stream.node_id()).filter(|id| *id != pw::constants::ID_ANY);
        Some(Own {
            sink: id(&self.capture)?,
            playing: id(&self.playback)?,
        })
    }

    /// Tells the programs on one side how far away the other side is. Video
    /// players use this to keep picture and sound together.
    pub fn pass_on(&self, latency: &Latency, own: u32) {
        let stream = if latency.direction == Direction::Input {
            &self.capture
        } else {
            &self.playback
        };
        let bytes = latency.extended(own);
        if let Some(pod) = Pod::from_bytes(&bytes) {
            // Only a report: sound works without it.
            let _ = stream.update_params(&mut [pod]);
        }
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        // Disconnecting waits for the audio thread to let go. Only then is it
        // safe to drop what the callbacks use.
        let _ = self.capture.disconnect();
        let _ = self.playback.disconnect();
        self.capture_listener = None;
        self.playback_listener = None;
    }
}

fn on_state(
    name: &'static str,
    notes: &Notes,
) -> impl FnMut(&Stream, &mut (), StreamState, StreamState) + 'static {
    let notes = notes.clone();
    move |_, (), _, state| {
        if let StreamState::Error(error) = state {
            notes.push(Note::StreamFailed(format!("{name}: {error}")));
        } else {
            notes.push(Note::StreamChanged);
        }
    }
}

/// Runs on the main thread, unlike `process`.
fn on_param(
    direction: Direction,
    notes: &Notes,
) -> impl FnMut(&Stream, &mut (), u32, Option<&Pod>) + 'static {
    let notes = notes.clone();
    move |_, (), id, pod| {
        let Some(pod) = pod else {
            return;
        };
        if id == ParamType::Format.as_raw() {
            if let Some(rate) = params::sample_rate(pod) {
                notes.push(Note::SampleRate(rate));
            }
        } else if id == ParamType::Latency.as_raw()
            && let Some(latency) = Latency::parse(pod)
            // Each stream also hears about its own side. That is what we said.
            && latency.direction == direction
        {
            notes.push(Note::Latency(latency));
        }
    }
}

/// Takes in what programs play, on the audio thread.
fn run(
    mut audio: AudioProcessor,
    mut sound: Producer<Frame>,
    playback: StreamRc,
) -> impl FnMut(&Stream, &mut ()) + 'static {
    let mut chunk = [[0.0f32; 2]; CHUNK];
    move |stream, ()| {
        // More than one buffer waits only after a stall.
        while let Some(mut buffer) = stream.dequeue_buffer() {
            let Some(data) = buffer.datas_mut().first_mut() else {
                continue;
            };
            let start = data.chunk().offset() as usize;
            let end = start.saturating_add(data.chunk().size() as usize);
            let Some(bytes) = data.data().and_then(|bytes| bytes.get(start..end)) else {
                continue;
            };
            let (samples, _) = bytes.as_chunks::<{ size_of::<f32>() }>();
            let (frames, _) = samples.as_chunks::<2>();
            for part in frames.chunks(CHUNK) {
                let chunk = &mut chunk[..part.len()];
                for (frame, bytes) in chunk.iter_mut().zip(part) {
                    *frame = bytes.map(f32::from_le_bytes);
                }
                audio.process(chunk);
                for frame in chunk {
                    // Full only if the device has stopped asking. Then nobody
                    // hears this anyway.
                    let _ = sound.push(*frame);
                }
            }
        }
        // Fails while there is no device to play on, which is fine.
        let _ = playback.trigger_process();
    }
}

/// Hands the result to the device, on the audio thread.
fn play(
    mut sound: Consumer<Frame>,
    short: Arc<AtomicU32>,
) -> impl FnMut(&Stream, &mut ()) + 'static {
    move |stream, ()| {
        let Some(mut buffer) = stream.dequeue_buffer() else {
            return;
        };
        let wanted = buffer.requested() as usize;
        let Some(data) = buffer.datas_mut().first_mut() else {
            return;
        };
        let Some(bytes) = data.data() else {
            return;
        };
        let (samples, _) = bytes.as_chunks_mut::<{ size_of::<f32>() }>();
        let (frames, _) = samples.as_chunks_mut::<2>();
        let mut count = frames.len();
        if wanted > 0 {
            count = count.min(wanted);
        }

        // Everything needed was made in this cycle. Anything more was left over
        // when the device stopped, and keeping it would add delay for good.
        let ready = sound.slots();
        for _ in count..ready {
            let _ = sound.pop();
        }
        if ready < count {
            short.fetch_add(1, Relaxed);
        }
        for frame in &mut frames[..count] {
            *frame = sound.pop().unwrap_or([0.0; 2]).map(f32::to_le_bytes);
        }

        let chunk = data.chunk_mut();
        *chunk.offset_mut() = 0;
        *chunk.stride_mut() = FRAME_BYTES as i32;
        *chunk.size_mut() = (count * FRAME_BYTES) as u32;
    }
}

/// Notes from callbacks, to deal with once PipeWire has finished with them.
impl Notes {
    pub fn push(&self, note: Note) {
        self.0.borrow_mut().push_back(note);
    }

    pub fn pop(&self) -> Option<Note> {
        self.0.borrow_mut().pop_front()
    }

    pub fn new() -> Self {
        Self(Rc::new(RefCell::new(VecDeque::new())))
    }
}
