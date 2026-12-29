//! Messages as bytes.
//!
//! A message is its length as four bytes, lowest first, and then that many
//! bytes in the postcard format. The length is checked before any memory is
//! set aside for it.

use std::io::{self, Read, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{Event, Request, VERSION};

/// Longest message the engine accepts.
pub const MAX_REQUEST: usize = 16 * 1024;
/// Longest message the interface accepts.
pub const MAX_EVENT: usize = 1024 * 1024;

const MAGIC: [u8; 6] = *b"SLUICE";

/// What a client wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// To send requests and receive events.
    Talk,
    /// To end the engine, whichever version it is.
    Stop,
}

/// The first bytes in each direction. Must never change shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hello {
    pub version: u16,
    pub purpose: Purpose,
}

impl Hello {
    pub const SIZE: usize = 9;

    pub fn new(purpose: Purpose) -> Self {
        Self {
            version: VERSION,
            purpose,
        }
    }

    pub fn write(self, to: &mut impl Write) -> io::Result<()> {
        let mut bytes = [0; Self::SIZE];
        bytes[..6].copy_from_slice(&MAGIC);
        bytes[6..8].copy_from_slice(&self.version.to_le_bytes());
        bytes[8] = match self.purpose {
            Purpose::Talk => 0,
            Purpose::Stop => 1,
        };
        to.write_all(&bytes)
    }

    pub fn read(from: &mut impl Read) -> io::Result<Self> {
        let mut bytes = [0; Self::SIZE];
        from.read_exact(&mut bytes)?;
        if bytes[..6] != MAGIC {
            return Err(invalid("the other side is not Sluice"));
        }
        Ok(Self {
            version: u16::from_le_bytes([bytes[6], bytes[7]]),
            purpose: match bytes[8] {
                0 => Purpose::Talk,
                1 => Purpose::Stop,
                _ => return Err(invalid("unknown purpose")),
            },
        })
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn encode(message: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut bytes = postcard::to_extend(message, vec![0; 4]).map_err(io::Error::other)?;
    let length = u32::try_from(bytes.len() - 4).map_err(io::Error::other)?;
    bytes[..4].copy_from_slice(&length.to_le_bytes());
    Ok(bytes)
}

fn decode<T: DeserializeOwned>(from: &mut impl Read, limit: usize) -> io::Result<T> {
    let mut length = [0; 4];
    from.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > limit {
        return Err(invalid("the message is too long"));
    }
    let mut bytes = vec![0; length];
    from.read_exact(&mut bytes)?;
    match postcard::take_from_bytes(&bytes) {
        Ok((message, [])) => Ok(message),
        Ok(_) => Err(invalid("the message has bytes left over")),
        Err(_) => Err(invalid("the message makes no sense")),
    }
}

pub fn encode_request(request: &Request) -> io::Result<Vec<u8>> {
    encode(request)
}

pub fn encode_event(event: &Event) -> io::Result<Vec<u8>> {
    encode(event)
}

pub fn read_request(from: &mut impl Read) -> io::Result<Request> {
    let request: Request = decode(from, MAX_REQUEST)?;
    if request.is_sound() {
        Ok(request)
    } else {
        Err(invalid("the request asks for too much"))
    }
}

pub fn read_event(from: &mut impl Read) -> io::Result<Event> {
    let event: Event = decode(from, MAX_EVENT)?;
    if event.is_sound() {
        Ok(event)
    } else {
        Err(invalid("the event contradicts itself"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Health, MAX_NAME, MAX_POINTS, Meters, Model, Output, State};
    use sluice_dsp::{Kind, MAX_BANDS, MAX_STAGES, Settings, Stage, StageId, TAP_FRAMES};

    fn state() -> Event {
        Event::State {
            after: 7,
            state: State {
                model: Model::neutral(),
                output: Some("speakers".into()),
                outputs: vec![Output {
                    name: "speakers".into(),
                    description: "Speakers".into(),
                }],
                playing_on: None,
                route_all: true,
                health: Health::Unavailable("gone".into()),
                sample_rate: 44_100,
                latency: 95,
            },
        }
    }

    #[test]
    fn messages_survive_the_trip() {
        let event = state();
        let bytes = encode_event(&event).unwrap();
        assert_eq!(read_event(&mut &bytes[..]).unwrap(), event);

        let request = Request {
            number: 1,
            command: Command::Insert(2, Stage::new(StageId(4), Kind::Equaliser)),
        };
        let bytes = encode_request(&request).unwrap();
        assert_eq!(read_request(&mut &bytes[..]).unwrap(), request);

        let hello = Hello::new(Purpose::Stop);
        let mut bytes = Vec::new();
        hello.write(&mut bytes).unwrap();
        assert_eq!(bytes.len(), Hello::SIZE);
        assert_eq!(Hello::read(&mut &bytes[..]).unwrap(), hello);
    }

    #[test]
    fn the_largest_messages_fit_their_limits() {
        let mut stage = Stage::new(StageId(u32::MAX), Kind::Equaliser);
        let Settings::Equaliser(bands) = &mut stage.settings else {
            panic!("asked for an equaliser");
        };
        bands.resize(MAX_BANDS, bands[0]);
        for command in [
            Command::Insert(255, stage),
            Command::Output(Some("x".repeat(MAX_NAME))),
        ] {
            let request = Request {
                number: u32::MAX,
                command,
            };
            assert!(encode_request(&request).unwrap().len() < MAX_REQUEST);
        }
        // A tenth of a second at 192 kHz.
        let blocks = 19_200 / TAP_FRAMES;
        let meters = Event::Meters(Meters {
            sample_rate: 192_000,
            stages: vec![StageId(u32::MAX); MAX_STAGES],
            heard: (1 << MAX_POINTS) - 1,
            peaks: vec![1.0; blocks * MAX_POINTS],
            reductions: vec![1.0; blocks * MAX_STAGES],
            sound: vec![1.0; blocks * MAX_POINTS * TAP_FRAMES],
        });
        assert!(encode_event(&meters).unwrap().len() < MAX_EVENT);
    }

    #[test]
    fn oversized_messages_are_refused_before_reading_them() {
        let bytes = u32::MAX.to_le_bytes();
        let error = read_request(&mut &bytes[..]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        let request = Request {
            number: 0,
            command: Command::Output(Some("x".repeat(MAX_NAME + 1))),
        };
        let bytes = encode_request(&request).unwrap();
        assert!(read_request(&mut &bytes[..]).is_err());
    }

    #[test]
    fn damaged_messages_are_errors_and_nothing_worse() {
        // Xorshift: the same damage on every run.
        let mut noise = 0x9e37_79b9u32;
        let mut random = move || {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            noise as usize
        };
        let good = encode_event(&state()).unwrap();
        for _ in 0..20_000 {
            let mut bytes = good.clone();
            for _ in 0..1 + random() % 4 {
                let at = 4 + random() % (bytes.len() - 4);
                bytes[at] = random() as u8;
            }
            let _ = read_event(&mut &bytes[..]);
            let _ = read_request(&mut &bytes[..]);
            let cut = random() % good.len();
            assert!(read_event(&mut &good[..cut]).is_err());
        }
    }

    #[test]
    fn only_sluice_gets_past_the_hello() {
        for wrong in [&b"GET / HTTP/1.1"[..], b"SLUICE", b"SLUICE\x01\x00\x09"] {
            assert!(Hello::read(&mut &wrong[..]).is_err());
        }
    }
}
