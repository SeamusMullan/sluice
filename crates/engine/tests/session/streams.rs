//! A program that plays, and one that records. Both work on PipeWire's audio
//! thread with everything already in memory, so they never stutter themselves.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use pipewire as pw;
use pw::properties::{PropertiesBox, properties};
use pw::spa::param::ParamType;
use pw::spa::param::audio::{AudioFormat, AudioInfoRaw, MAX_CHANNELS};
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Pod, Value};
use pw::spa::utils::{Direction, SpaTypes};
use pw::stream::{Stream, StreamBox, StreamFlags};

type Sound = Vec<[f32; 2]>;

/// A stream on a thread of its own, until it is dropped.
struct Running {
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Running {
    fn start(
        remote: &str,
        direction: Direction,
        rate: u32,
        props: impl FnOnce() -> PropertiesBox + Send + 'static,
        process: impl FnMut(&Stream, &mut ()) + Send + 'static,
    ) -> Self {
        assert!(remote.starts_with('/'), "never the usual server");
        let remote = remote.to_owned();
        let (quit, quitting) = pw::channel::channel();
        let (started, starting) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            pw::init();
            let main_loop = pw::main_loop::MainLoopRc::new(None).unwrap();
            let context = pw::context::ContextRc::new(&main_loop, None).unwrap();
            let remote = properties! { *pw::keys::REMOTE_NAME => remote };
            let core = context.connect_rc(Some(remote)).unwrap();
            let stream = StreamBox::new(&core, "test", props()).unwrap();
            let listener = stream.add_local_listener().process(process);
            let listener = listener.register().unwrap();
            let format = format(rate);
            let flags =
                StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
            stream
                .connect(
                    direction,
                    None,
                    flags,
                    &mut [Pod::from_bytes(&format).unwrap()],
                )
                .unwrap();
            let ender = main_loop.clone();
            let _quitting = quitting.attach(main_loop.loop_(), move |()| ender.quit());
            started.send(()).unwrap();
            main_loop.run();
            stream.disconnect().unwrap();
            drop(listener);
        });
        starting.recv().expect("the stream should start");
        Self {
            quit,
            thread: Some(thread),
        }
    }

    fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.quit.send(());
            let _ = thread.join();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

fn format(rate: u32) -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(rate);
    info.set_channels(2);
    let mut position = [0; MAX_CHANNELS];
    position[..2].copy_from_slice(&[3, 4]);
    info.set_position(position);
    let object = Value::Object(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    });
    let cursor = std::io::Cursor::new(Vec::new());
    let (cursor, _) = PodSerializer::serialize(cursor, &object).unwrap();
    cursor.into_inner()
}

pub struct Player {
    _stream: Running,
    position: Arc<AtomicUsize>,
    length: usize,
}

impl Player {
    pub fn start(remote: &str, sound: Sound, rate: u32, target: Option<&str>) -> Self {
        let position = Arc::new(AtomicUsize::new(0));
        let length = sound.len();
        let at = position.clone();
        let process = move |stream: &Stream, (): &mut ()| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let wanted = buffer.requested() as usize;
            let data = &mut buffer.datas_mut()[0];
            let bytes = data.data().unwrap();
            let count = wanted.min(bytes.len() / 8);
            let start = at.fetch_add(count, Relaxed);
            for (n, frame) in bytes.as_chunks_mut::<8>().0[..count].iter_mut().enumerate() {
                let [left, right] = sound.get(start + n).copied().unwrap_or([0.0; 2]);
                frame[..4].copy_from_slice(&left.to_le_bytes());
                frame[4..].copy_from_slice(&right.to_le_bytes());
            }
            *data.chunk_mut().offset_mut() = 0;
            *data.chunk_mut().stride_mut() = 8;
            *data.chunk_mut().size_mut() = 8 * count as u32;
        };
        let target = target.map(String::from);
        let props = move || {
            let mut props = properties! {
                *pw::keys::MEDIA_TYPE => "Audio",
                *pw::keys::MEDIA_CATEGORY => "Playback",
                *pw::keys::NODE_NAME => "test-player",
            };
            if let Some(target) = target {
                props.insert(*pw::keys::TARGET_OBJECT, target);
            }
            props
        };
        Self {
            _stream: Running::start(remote, Direction::Output, rate, props, process),
            position,
            length,
        }
    }

    pub fn position(&self) -> usize {
        self.position.load(Relaxed)
    }

    /// Whether everything has been played, and a little silence after it.
    pub fn is_done(&self) -> bool {
        self.position() > self.length + 9_600
    }
}

pub struct Recorder {
    stream: Running,
    sound: Arc<Mutex<Sound>>,
    length: Arc<AtomicUsize>,
}

impl Recorder {
    pub fn start(remote: &str, device: &str, rate: u32) -> Self {
        // The audio thread is the only one to lock this while recording.
        let sound = Arc::new(Mutex::new(Sound::with_capacity(120 * rate as usize)));
        let length = Arc::new(AtomicUsize::new(0));
        let (into, counted) = (sound.clone(), length.clone());
        let process = move |stream: &Stream, (): &mut ()| {
            while let Some(mut buffer) = stream.dequeue_buffer() {
                let data = &mut buffer.datas_mut()[0];
                let start = data.chunk().offset() as usize;
                let size = data.chunk().size() as usize;
                let bytes = &data.data().unwrap()[start..start + size];
                let mut sound = into.lock().unwrap();
                for frame in bytes.as_chunks::<4>().0.as_chunks::<2>().0 {
                    sound.push(frame.map(f32::from_le_bytes));
                }
                counted.store(sound.len(), Relaxed);
            }
        };
        let device = device.to_owned();
        let props = move || {
            properties! {
                *pw::keys::MEDIA_TYPE => "Audio",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::NODE_NAME => "test-recorder",
                *pw::keys::STREAM_CAPTURE_SINK => "true",
                *pw::keys::NODE_DONT_RECONNECT => "true",
                *pw::keys::TARGET_OBJECT => device,
            }
        };
        Self {
            stream: Running::start(remote, Direction::Input, rate, props, process),
            sound,
            length,
        }
    }

    pub fn len(&self) -> usize {
        self.length.load(Relaxed)
    }

    pub fn finish(mut self) -> Sound {
        self.stream.stop();
        std::mem::take(&mut *self.sound.lock().unwrap())
    }
}
