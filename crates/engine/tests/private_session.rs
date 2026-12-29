//! Runs the engine against a real PipeWire, in a session that has nothing to do
//! with the sound of whoever runs this. See `scripts/private-pipewire.sh`.
//!
//!     cargo test -p sluice-engine -- --ignored --skip a_minute
//!
//! The audio threads need permission for real-time scheduling. Without it, the
//! shortest cycles stutter now and then whatever Sluice does. For machines like
//! that, `SLUICE_TEST_MAY_STUTTER=1` uses long cycles where the length does not
//! matter, and allows a few attempts where it does.
#![cfg(target_os = "linux")]

mod session;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use session::{Client, Process, Session, wait_until};
use sluice_dsp::eq::{Band, Shape};
use sluice_dsp::tune::Tune;
use sluice_dsp::{
    Edit, Frame, Kind, Processor, Settings, Stage, StageId, TAP_FRAMES, compressor, limiter,
};
use sluice_protocol::wire::{Hello, Purpose};
use sluice_protocol::{Command, Health, Model};

const SECOND: Duration = Duration::from_secs(1);

fn may_stutter() -> bool {
    std::env::var_os("SLUICE_TEST_MAY_STUTTER").is_some()
}

/// Cycle length for tests that listen closely but are about something else.
fn usual_cycle() -> u32 {
    if may_stutter() { 1_024 } else { 64 }
}

fn tune(seconds: f32, rate: u32) -> Vec<Frame> {
    let mut tune = Tune::new(rate as f32);
    let frames = (seconds * rate as f32) as usize;
    (0..frames).map(|_| tune.next_frame()).collect()
}

/// Silence first, in which the effects reach their settings, then the tune.
fn silence_and_tune(seconds: f32, rate: u32) -> Vec<Frame> {
    let mut sound = vec![[0.0; 2]; 3 * rate as usize];
    sound.append(&mut tune(seconds, rate));
    sound
}

fn sine(freq: f32, amplitude: f32, seconds: f32) -> Vec<Frame> {
    let step = std::f64::consts::TAU * f64::from(freq) / 48_000.0;
    let frames = (seconds * 48_000.0) as u32;
    (0..frames)
        .map(|n| [((f64::from(n) * step).sin() as f32) * amplitude; 2])
        .collect()
}

/// What the effects make of a sound without PipeWire.
fn offline(model: &Model, sound: &[Frame], rate: u32) -> Vec<Frame> {
    let mut frames = sound.to_vec();
    // Room for the delay of a full chain.
    frames.resize(sound.len() + 2_000, [0.0; 2]);
    let mut processor = Processor::new(model.chain(rate as f32));
    drop(processor.process(&mut frames, |_| {}));
    frames
}

fn is_sound(frame: &Frame) -> bool {
    frame.iter().any(|x| x.abs() > 1e-4)
}

/// Whether `recorded` contains `expected` from its first sound to its last,
/// without a single sample missing, doubled or different.
fn contains(recorded: &[Frame], expected: &[Frame]) -> Result<(), String> {
    let from = expected.iter().position(is_sound).unwrap();
    let to = expected.iter().rposition(is_sound).unwrap() + 1;
    let expected = &expected[from..to];
    let start = recorded.iter().position(is_sound);
    let recorded = &recorded[start.ok_or("silence was recorded")?..];
    if recorded.len() < expected.len() {
        let (got, all) = (recorded.len(), expected.len());
        return Err(format!("{got} frames recorded, not {all}"));
    }
    // A thousandth of a decibel, for what the compressor still remembers of the
    // sound before.
    let differs = |(a, b): (&Frame, &Frame)| {
        (0..2).any(|side| (a[side] - b[side]).abs() > 1e-6 + 1e-4 * b[side].abs())
    };
    let pairs = || recorded.iter().zip(expected);
    let Some(at) = pairs().position(differs) else {
        return Ok(());
    };
    let count = pairs().filter(|pair| differs(*pair)).count();
    Err(format!(
        "frame {at} of {} is {:?} and not {:?}; {count} differ",
        expected.len(),
        recorded[at],
        expected[at]
    ))
}

#[track_caller]
fn assert_contains(recorded: &[Frame], expected: &[Frame]) {
    if let Err(problem) = contains(recorded, expected) {
        panic!("{problem}");
    }
}

/// Plays through Sluice and returns what the device got.
fn play_through(session: &Session, sound: Vec<Frame>, rate: u32) -> Vec<Frame> {
    let recorder = session.record("device-a", rate);
    let player = session.play(sound, rate, Some("sluice"));
    wait_until("the sound ends", || player.is_done());
    recorder.finish()
}

/// Settings under which every effect has a lot to do.
fn work_hard(client: &mut Client) {
    let ids: Vec<StageId> = client.model().stages.iter().map(|stage| stage.id).collect();
    let band = Band::new(Shape::Peak, 300.0, 6.0, 1.5);
    client.ask(Command::Edit(ids[0], Edit::Band(1, band)));
    let settings = compressor::Settings {
        threshold_db: -30.0,
        makeup_db: 9.0,
        ..Default::default()
    };
    client.ask(Command::Edit(ids[1], Edit::Compressor(settings)));
    client.ask(Command::Bypass(ids[1], false));
    let settings = limiter::Settings {
        drive_db: 6.0,
        ..Default::default()
    };
    client.ask(Command::Edit(ids[2], Edit::Limiter(settings)));
}

#[test]
#[ignore = "needs PipeWire"]
fn output_matches_the_effects_offline_at_every_cycle_length_and_rate() {
    let session = Session::start_alone();
    let (_engine, mut client) = session.engine_and_client();
    work_hard(&mut client);
    for (quantum, rate) in [
        (64, 48_000),
        (32, 48_000),
        (47, 48_000),
        (512, 48_000),
        (2_048, 48_000),
        (8_192, 48_000),
        (64, 44_100),
        (1_024, 44_100),
        (64, 96_000),
        (64, 48_000),
    ] {
        eprintln!("{quantum} frames at {rate} Hz");
        session.force(quantum, rate);
        // The engine learns the rate when sound first flows.
        drop(play_through(&session, tune(0.2, rate), rate));
        client.wait_for("the rate changes", |state| state.sample_rate == rate);
        let sound = silence_and_tune(3.0, rate);
        let expected = offline(client.model(), &sound, rate);
        let mut attempts = if may_stutter() { 5 } else { 1 };
        while let Err(problem) = contains(&play_through(&session, sound.clone(), rate), &expected) {
            attempts -= 1;
            assert!(attempts > 0, "{problem}");
            eprintln!("trying again: {problem}");
        }
    }
}

/// Largest change of slope: small for a sine, large for a click.
fn roughness(frames: &[Frame]) -> f32 {
    frames
        .windows(3)
        .map(|w| (w[0][0] - 2.0 * w[1][0] + w[2][0]).abs())
        .fold(0.0, f32::max)
}

#[test]
#[ignore = "needs PipeWire"]
fn changes_while_playing_do_not_click() {
    let session = Session::start_alone();
    let (_engine, mut client) = session.engine_and_client();
    session.force(usual_cycle(), 48_000);
    work_hard(&mut client);
    let ids: Vec<StageId> = client.model().stages.iter().map(|stage| stage.id).collect();
    let recorder = session.record("device-a", 48_000);
    let player = session.play(sine(220.0, 0.1, 9.0), 48_000, Some("sluice"));
    wait_until("the sound settles", || player.position() > 48_000);
    let steady = recorder.len();

    let new = Stage::new(StageId(77), Kind::Limiter);
    for step in 0..30u8 {
        let gain = f32::from(step % 5) * 2.0;
        let band = Band::new(Shape::Peak, 200.0 + 50.0 * gain, gain, 1.0);
        client.ask(Command::Edit(ids[0], Edit::Band(1, band)));
        client.ask(Command::Move(ids[usize::from(step) % 3], step % 2));
        client.ask(Command::Insert(1, new.clone()));
        std::thread::sleep(Duration::from_millis(30));
        client.ask(Command::Bypass(ids[1], step % 2 == 0));
        client.ask(Command::BypassAll(step % 4 == 0));
        client.ask(Command::Remove(new.id));
        std::thread::sleep(Duration::from_millis(30));
        client.ask(Command::Open(step % 10 != 9));
        std::thread::sleep(Duration::from_millis(60));
    }
    client.ask(Command::BypassAll(false));
    client.ask(Command::Open(true));
    let busy = recorder.len();
    wait_until("the sound ends", || player.is_done());
    let recorded = recorder.finish();
    // Leaves out the start and the end of the sound itself.
    let from = recorded.iter().position(is_sound).unwrap() + 24_000;
    let calm = roughness(&recorded[from..steady]);
    let changing = roughness(&recorded[from..busy]);
    eprintln!("steady {calm}, changing {changing}");
    // Even a step of a hundredth, far below the sound itself, would show.
    assert!(changing < 0.003, "{changing} against {calm}");
    let limit = 10f32.powf(-1.0 / 20.0) * 1.001;
    assert!(recorded.iter().flatten().all(|x| x.abs() <= limit));
}

#[test]
#[ignore = "needs PipeWire"]
fn clients_can_do_anything_without_harming_the_sound() {
    let session = Session::start_alone();
    let (_engine, mut client) = session.engine_and_client();
    session.force(usual_cycle(), 48_000);
    work_hard(&mut client);
    let model = client.model().clone();
    let sound = silence_and_tune(8.0, 48_000);
    let recorder = session.record("device-a", 48_000);
    let player = session.play(sound.clone(), 48_000, Some("sluice"));
    wait_until("the sound starts", || player.position() > 3 * 48_000);

    // One that asks for everything and never reads it.
    let mut slow = UnixStream::connect(session.socket()).unwrap();
    Hello::new(Purpose::Talk).write(&mut slow).unwrap();
    slow.write_all(&[3, 0, 0, 0, 1, 9, 1]).unwrap();
    // One that vanishes in the middle of a message, again and again.
    for _ in 0..20 {
        let mut broken = UnixStream::connect(session.socket()).unwrap();
        Hello::new(Purpose::Talk).write(&mut broken).unwrap();
        broken.write_all(&[200, 0, 0, 0, 1, 2, 3]).unwrap();
    }
    // Ones that talk nonsense, or far too much. The engine hangs up on them.
    for nonsense in [&[0xff; 64][..], &[5, 0, 0, 0, 9, 9, 9, 9, 9]] {
        let mut stream = UnixStream::connect(session.socket()).unwrap();
        Hello::new(Purpose::Talk).write(&mut stream).unwrap();
        stream.write_all(nonsense).unwrap();
        let _ = stream.read_to_end(&mut Vec::new());
    }
    let mut stranger = UnixStream::connect(session.socket()).unwrap();
    stranger.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    let mut answer = Vec::new();
    let _ = stranger.read_to_end(&mut answer);
    assert!(answer.is_empty());
    // More than there is room for.
    let crowd: Vec<_> = (0..40)
        .map(|_| UnixStream::connect(session.socket()))
        .collect();
    std::thread::sleep(SECOND);
    drop(crowd);
    // The good client leaves without a word, and another comes.
    client.ask(Command::Meters(true));
    drop(client);
    std::thread::sleep(Duration::from_millis(2_200));
    let client = session.client();
    assert_eq!(*client.model(), model);

    wait_until("the sound ends", || player.is_done());
    let recorded = recorder.finish();
    assert_contains(&recorded, &offline(&model, &sound, 48_000));
}

#[test]
#[ignore = "needs PipeWire"]
fn meters_show_the_real_sound() {
    let session = Session::start();
    let (_engine, mut client) = session.engine_and_client();
    session.force(64, 48_000);
    let _player = session.play(sine(1_000.0, 0.5, 60.0), 48_000, Some("sluice"));
    client.listen(SECOND);
    assert!(client.meters.is_empty(), "nobody asked");
    client.ask(Command::Meters(true));
    client.listen(SECOND);
    client.meters.clear();
    client.listen(SECOND);

    let blocks: usize = client.meters.iter().map(|meters| meters.len()).sum();
    let frames = blocks * TAP_FRAMES;
    assert!(
        (40_000..56_000).contains(&frames),
        "{frames} frames in a second"
    );
    let meters = &client.meters[client.meters.len() / 2];
    assert_eq!((meters.sample_rate, meters.stages.len()), (48_000, 3));
    let block = meters.block(0).unwrap();
    assert!((block.peaks[0] - 0.5).abs() < 0.03, "{:?}", block.peaks);
    let sound = block.sound(0).expect("the equaliser needs the sound");
    assert!(sound.iter().any(|x| x.abs() > 0.4));
    assert!(block.sound(3).is_none(), "the limiter does not");
}

#[test]
#[ignore = "needs PipeWire"]
fn the_switch_sends_everything_through_sluice_and_back() {
    let session = Session::start();
    session.configure_default("device-a");
    let (_engine, mut client) = session.engine_and_client();
    let _player = session.play(sine(440.0, 0.1, 120.0), 48_000, None);
    let plays_on = |name: &str| session.plays_on("test-player") == [name];
    wait_until("the sound starts", || plays_on("device-a"));
    let default = || session.default("default.audio.sink").unwrap();
    assert_eq!(default(), "device-a", "starting the engine changes nothing");
    assert!(!client.state().route_all);

    client.ask(Command::RouteAll(true));
    wait_until("programs move to Sluice", || plays_on("sluice"));
    assert_eq!(default(), "sluice");
    client.wait_for("it plays on", |s| {
        s.playing_on.as_deref() == Some("device-a")
    });

    client.ask(Command::RouteAll(false));
    wait_until("programs move back", || plays_on("device-a"));
    assert_eq!(default(), "device-a");
    let configured = session.default("default.configured.audio.sink");
    assert_eq!(configured.as_deref(), Some("device-a"));

    // The session manager remembers Sluice now. With the switch off, it must
    // not come back to it when the device goes away.
    session.unplug("device-a");
    wait_until("programs move on", || plays_on("device-b"));
    std::thread::sleep(SECOND);
    assert_eq!(default(), "device-b");
    session.plug_in("device-a", 1_000);
    wait_until("the device is used again", || plays_on("device-a"));
    client.listen(SECOND);
    assert!(!client.state().route_all);
}

#[test]
#[ignore = "needs PipeWire"]
fn with_the_switch_on_the_device_may_come_and_go() {
    let session = Session::start();
    let (_engine, mut client) = session.engine_and_client();
    let _player = session.play(sine(440.0, 0.1, 120.0), 48_000, None);
    client.ask(Command::RouteAll(true));
    let playing_on = |client: &mut Client, name: &str| {
        client.wait_for(name, |state| state.playing_on.as_deref() == Some(name));
        assert!(client.state().route_all);
        wait_until("programs stay with Sluice", || {
            session.plays_on("test-player") == ["sluice"]
        });
    };
    playing_on(&mut client, "device-a");
    session.unplug("device-a");
    playing_on(&mut client, "device-b");
    session.plug_in("device-a", 1_000);
    playing_on(&mut client, "device-a");
}

#[test]
#[ignore = "needs PipeWire"]
fn another_default_picked_elsewhere_turns_the_switch_off() {
    let session = Session::start();
    let (_engine, mut client) = session.engine_and_client();
    client.ask(Command::RouteAll(true));
    wait_until("Sluice is the default", || {
        session.default("default.audio.sink").as_deref() == Some("sluice")
    });
    session.configure_default("device-b");
    client.wait_for("the switch follows", |state| !state.route_all);
    client.wait_for("the sound follows", |state| {
        state.playing_on.as_deref() == Some("device-b")
    });
}

/// Ends the engine with the switch on, and checks that sound carries on.
fn end_while_routing(signal: &str) {
    let session = Session::start();
    session.configure_default("device-b");
    let (engine, mut client) = session.engine_and_client();
    session.force(64, 48_000);
    let _player = session.play(sine(440.0, 0.1, 120.0), 48_000, None);
    client.ask(Command::RouteAll(true));
    let plays_on = |name: &str| session.plays_on("test-player") == [name];
    wait_until("programs move to Sluice", || plays_on("sluice"));
    client.wait_for("it plays on", |s| {
        s.playing_on.as_deref() == Some("device-b")
    });

    engine.signal(signal);
    let (ended_well, _) = engine.finish();
    assert_eq!(ended_well, signal != "-KILL");
    wait_until("programs move back", || plays_on("device-b"));
    assert_eq!(
        session.default("default.audio.sink").as_deref(),
        Some("device-b")
    );
    if signal != "-KILL" {
        let configured = session.default("default.configured.audio.sink");
        assert_eq!(configured.as_deref(), Some("device-b"));
        assert!(!session.socket().exists());
    }
    let recorder = session.record("device-b", 48_000);
    std::thread::sleep(SECOND);
    let recorded = recorder.finish();
    let heard = recorded.iter().filter(|frame| is_sound(frame)).count();
    assert!(heard > recorded.len() / 2, "{heard} of {}", recorded.len());

    // The next engine continues, and still knows the way back.
    let (_engine, mut client) = session.engine_and_client();
    assert!(client.state().route_all);
    wait_until("programs move to Sluice again", || plays_on("sluice"));
    client.wait_for("it plays on", |s| {
        s.playing_on.as_deref() == Some("device-b")
    });
    client.ask(Command::RouteAll(false));
    wait_until("programs move back again", || plays_on("device-b"));
}

#[test]
#[ignore = "needs PipeWire"]
fn sigterm_gives_the_default_back() {
    end_while_routing("-TERM");
}

#[test]
#[ignore = "needs PipeWire"]
fn sigint_gives_the_default_back() {
    end_while_routing("-INT");
}

#[test]
#[ignore = "needs PipeWire"]
fn a_crash_leaves_the_previous_default_in_use() {
    end_while_routing("-KILL");
}

#[test]
#[ignore = "needs PipeWire"]
fn ending_gives_programs_time_to_move() {
    let session = Session::start();
    session.force(usual_cycle(), 48_000);
    let (engine, mut client) = session.engine_and_client();
    client.ask(Command::RouteAll(true));
    let _player = session.play(sine(440.0, 0.1, 60.0), 48_000, None);
    wait_until("programs play through Sluice", || {
        session.plays_on("test-player") == ["sluice"]
            && !session.plays_on("sluice-output").is_empty()
    });
    let recorder = session.record("device-a", 48_000);
    client.sender.send(Command::Stop).unwrap();
    assert!(engine.finish().0);
    std::thread::sleep(SECOND);
    let recorded = recorder.finish();
    let quiet = recorded
        .split(|frame| frame[0].abs() > 1e-4)
        .map(<[Frame]>::len)
        .max();
    eprintln!("longest silence: {quiet:?} frames");
    assert!(quiet < Some(9_600), "programs should move, not be cut off");
}

#[test]
#[ignore = "needs PipeWire"]
fn the_chosen_device_may_come_and_go() {
    let session = Session::start();
    session.force(64, 48_000);
    let (_engine, mut client) = session.engine_and_client();
    let _player = session.play(sine(440.0, 0.1, 120.0), 48_000, Some("sluice"));
    let on = |client: &mut Client, name: &str| {
        let wanted = Some(name.to_owned());
        client.wait_for(name, |state| state.playing_on == wanted);
    };
    on(&mut client, "device-a");
    client.ask(Command::Output(Some("device-b".into())));
    on(&mut client, "device-b");
    session.unplug("device-b");
    on(&mut client, "device-a");
    assert_eq!(client.state().output.as_deref(), Some("device-b"));
    session.plug_in("device-b", 900);
    on(&mut client, "device-b");
    let recorder = session.record("device-b", 48_000);
    std::thread::sleep(SECOND);
    assert!(recorder.finish().iter().any(is_sound));

    client.ask(Command::Output(None));
    on(&mut client, "device-a");
    session.configure_default("device-b");
    on(&mut client, "device-b");
    // Even with every device gone, and asked to play into itself.
    client.ask(Command::Output(Some("sluice".into())));
    session.unplug("device-a");
    session.unplug("device-b");
    client.wait_for("nothing is left", |state| state.playing_on.is_none());
    std::thread::sleep(SECOND);
    assert!(session.plays_on("sluice-output").is_empty());
    session.plug_in("device-a", 1_000);
    on(&mut client, "device-a");
}

#[test]
#[ignore = "needs PipeWire"]
fn never_goes_round_in_circles_through_another_filter() {
    let session = Session::start();
    session.force(64, 48_000);
    let (_engine, mut client) = session.engine_and_client();
    // A filter that is the default and plays on the default.
    let mut filter = session.command("pw-loopback");
    filter
        .args(["--capture-props", "node.name=filter media.class=Audio/Sink"])
        .args(["--playback-props", "node.name=filter-output"]);
    let _filter = Process(filter.spawn().unwrap());
    wait_until("the filter plays", || {
        session.plays_on("filter-output") == ["device-a"]
    });
    session.configure_default("filter");
    client.wait_for("it follows", |s| s.playing_on.as_deref() == Some("filter"));
    client.ask(Command::RouteAll(true));
    client.wait_for("it plays past the filter", |state| {
        state.playing_on.as_deref() == Some("device-a")
    });
    client.ask(Command::Output(Some("filter".into())));
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(50));
        let ways = (
            session.plays_on("sluice-output"),
            session.plays_on("filter-output"),
        );
        assert!(
            ways != (vec!["filter".into()], vec!["sluice".into()]),
            "sound goes round in circles"
        );
    }
}

#[test]
#[ignore = "needs PipeWire"]
fn comes_back_when_the_servers_restart() {
    let session = Session::start_alone();
    let (_engine, mut client) = session.engine_and_client();
    session.kill_server("wireplumber");
    session.kill_server("pipewire");
    client.wait_for("the loss is reported", |state| {
        matches!(state.health, Health::Unavailable(_))
    });
    let _pipewire = session.start_server("pipewire");
    std::thread::sleep(Duration::from_millis(500));
    let _wireplumber = session.start_server("wireplumber");
    client.wait_for("it is back", |state| {
        state.health == Health::Ready && state.playing_on.is_some()
    });
    let sound = silence_and_tune(1.0, 48_000);
    session.force(usual_cycle(), 48_000);
    let recorded = play_through(&session, sound.clone(), 48_000);
    assert_contains(&recorded, &offline(client.model(), &sound, 48_000));
}

#[test]
#[ignore = "needs PipeWire"]
fn settings_survive_a_crash_and_a_broken_file() {
    let session = Session::start();
    let (engine, mut client) = session.engine_and_client();
    let id = client.model().stages[0].id;
    client.ask(Command::Move(id, 2));
    client.ask(Command::Output(Some("device-b".into())));
    let model = client.model().clone();
    // Settings are saved half a second after they change.
    std::thread::sleep(SECOND);
    engine.signal("-KILL");
    engine.finish();
    let (engine, client) = session.engine_and_client();
    assert_eq!(*client.model(), model);
    assert_eq!(client.state().output.as_deref(), Some("device-b"));

    engine.signal("-KILL");
    engine.finish();
    std::fs::write(session.settings(), "{ \"version\": 1, \"mod").unwrap();
    let (_engine, client) = session.engine_and_client();
    assert_eq!(*client.model(), Model::neutral());
    assert!(session.settings().with_extension("json.broken").exists());
}

#[test]
#[ignore = "needs PipeWire"]
fn there_is_only_one_engine_and_its_socket_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let session = Session::start();
    let (engine, client) = session.engine_and_client();
    let (started, log) = session.engine().finish();
    assert!(!started && log.contains("already running"), "{log}");
    let mode =
        |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&session.socket()), 0o600);
    assert_eq!(mode(session.socket().parent().unwrap()), 0o700);
    // An interface from another version can still end this engine.
    drop(client);
    sluice_protocol::client::stop(&session.socket()).unwrap();
    assert!(engine.finish().0);
}

#[test]
#[ignore = "needs PipeWire"]
fn programs_hear_how_long_sound_takes() {
    let session = Session::start();
    if session.version() < (1, 6) {
        eprintln!("skipped: this PipeWire does not pass on what streams report");
        return;
    }
    session.force(256, 48_000);
    let (_engine, mut client) = session.engine_and_client();
    let latency = |session: &Session| {
        // What a program playing into Sluice sees: the way from its input on.
        let id = session.node("sluice").unwrap();
        let dump: serde_json::Value = serde_json::from_str(&session.run("pw-dump", &[])).unwrap();
        let ports = dump.as_array().unwrap().iter().filter(|object| {
            object["info"]["props"]["node.id"] == id
                && object["info"]["props"]["port.name"] == "playback_FL"
        });
        let mut latencies = ports.flat_map(|port| port["info"]["params"]["Latency"].as_array());
        let latencies = latencies.next().unwrap().clone();
        let input = latencies
            .iter()
            .find(|l| l["direction"] == "Input")
            .unwrap();
        (
            input["minQuantum"].as_f64().unwrap(),
            input["minRate"].as_i64().unwrap(),
        )
    };
    let _player = session.play(sine(440.0, 0.1, 60.0), 48_000, Some("sluice"));
    wait_until("one limiter shows", || latency(&session).1 == 95);
    let direct = Stage::new(StageId(50), Kind::Limiter);
    client.ask(Command::Insert(0, direct));
    assert_eq!(client.state().latency, 190);
    wait_until("two limiters show", || latency(&session).1 == 190);
    eprintln!("{:?}", latency(&session));
    let Settings::Limiter(_) = client.model().stages[0].settings else {
        panic!("the new stage comes first");
    };
}

/// Not a check, but a measurement. Run it alone, in a release build:
///
///     cargo test --release -p sluice-engine -- --ignored --nocapture a_minute
#[test]
#[ignore = "needs PipeWire and a minute"]
fn a_minute_at_64_frames() {
    let session = Session::start_alone();
    session.force(64, 48_000);
    let errors = |session: &Session| {
        let top = session.run("pw-top", &["-b", "-n", "2"]);
        let lines = top
            .lines()
            .rev()
            .take_while(|line| !line.starts_with('S') || line.contains("---"));
        let ours = |line: &&str| {
            ["sluice", "sluice-output", "device-a", "test-player"]
                .contains(&line.split_whitespace().last().unwrap_or_default())
        };
        lines.filter(ours).map(String::from).collect::<Vec<_>>()
    };
    for full in [false, true] {
        let (engine, mut client) = session.engine_and_client();
        if full {
            for (index, kind) in (0..5u8).zip([Kind::Equaliser, Kind::Compressor].iter().cycle()) {
                let id = client.model().free_id();
                client.ask(Command::Insert(index, Stage::new(id, *kind)));
            }
        } else {
            work_hard(&mut client);
        }
        client.ask(Command::Meters(true));
        println!("{} effects", client.model().stages.len());
        let player = session.play(tune(20.0, 48_000).repeat(4), 48_000, Some("sluice"));
        wait_until("the sound starts", || player.position() > 9_600);
        println!("before:\n{}", errors(&session).join("\n"));
        for _ in 0..12 {
            client.listen(5 * SECOND);
            client.meters.clear();
        }
        println!("after:\n{}", errors(&session).join("\n"));
        engine.signal("-TERM");
        let (_, log) = engine.finish();
        println!("{log}");
        drop(player);
    }
}
