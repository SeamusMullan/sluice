//! PipeWire's parameters, to and from bytes.

use std::io::Cursor;

use pipewire::spa;
use spa::param::ParamType;
use spa::param::audio::{AudioFormat, AudioInfoRaw, MAX_CHANNELS};
use spa::pod::deserialize::PodDeserializer;
use spa::pod::serialize::PodSerializer;
use spa::pod::{Object, Pod, Property, Value};
use spa::utils::{Direction, SpaTypes};

/// Positions from `spa/param/audio/raw.h`.
const FRONT_LEFT: u32 = 3;
const FRONT_RIGHT: u32 = 4;

/// Keys from `spa/param/latency.h`.
const LATENCY_DIRECTION: u32 = 1;
const LATENCY_MIN_RATE: u32 = 4;
const LATENCY_MAX_RATE: u32 = 5;

fn bytes(object: Object) -> Vec<u8> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object))
        // Writing to memory cannot fail.
        .map_or_else(|_| Vec::new(), |(cursor, _)| cursor.into_inner())
}

/// Stereo floats. Leaves out the rate, so that the stream runs at the device's
/// and nothing has to be converted.
pub fn stereo() -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_channels(2);
    let mut position = [0; MAX_CHANNELS];
    position[..2].copy_from_slice(&[FRONT_LEFT, FRONT_RIGHT]);
    info.set_position(position);
    bytes(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    })
}

pub fn sample_rate(format: &Pod) -> Option<u32> {
    let mut info = AudioInfoRaw::new();
    info.parse(format).ok()?;
    (info.rate() > 0).then(|| info.rate())
}

/// How long sound takes to get from here to a device, or from a program to
/// here. Kept as PipeWire sent it, to pass on with our own delay added.
#[derive(Debug, Clone, PartialEq)]
pub struct Latency {
    pub direction: Direction,
    object: Object,
}

impl Latency {
    pub fn parse(pod: &Pod) -> Option<Self> {
        let (_, value) = PodDeserializer::deserialize_from::<Value>(pod.as_bytes()).ok()?;
        let Value::Object(object) = value else {
            return None;
        };
        let direction = object.properties.iter().find_map(|property| {
            let Value::Id(id) = property.value else {
                return None;
            };
            (property.key == LATENCY_DIRECTION).then(|| Direction::from_raw(id.0))
        })?;
        Some(Self { direction, object })
    }

    /// The same, `frames` longer.
    pub fn extended(&self, frames: u32) -> Vec<u8> {
        let frames = i32::try_from(frames).unwrap_or(i32::MAX);
        let mut object = self.object.clone();
        for key in [LATENCY_MIN_RATE, LATENCY_MAX_RATE] {
            let mut properties = object.properties.iter_mut();
            match properties.find(|property| property.key == key) {
                Some(Property {
                    value: Value::Int(rate),
                    ..
                }) => *rate = rate.saturating_add(frames),
                Some(_) => {}
                None => object
                    .properties
                    .push(Property::new(key, Value::Int(frames))),
            }
        }
        bytes(object)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spa::utils::Id;

    #[test]
    fn latency_grows_by_our_own() {
        let object = Object {
            type_: SpaTypes::ObjectParamLatency.as_raw(),
            id: ParamType::Latency.as_raw(),
            properties: vec![
                Property::new(LATENCY_DIRECTION, Value::Id(Id(1))),
                Property::new(2, Value::Float(1.5)),
                Property::new(LATENCY_MIN_RATE, Value::Int(10)),
            ],
        };
        let raw = bytes(object);
        let latency = Latency::parse(Pod::from_bytes(&raw).unwrap()).unwrap();
        assert_eq!(latency.direction, Direction::Output);
        let longer = latency.extended(95);
        let longer = Latency::parse(Pod::from_bytes(&longer).unwrap()).unwrap();
        let find = |key| {
            let mut properties = longer.object.properties.iter();
            properties.find(|p| p.key == key).map(|p| p.value.clone())
        };
        assert_eq!(find(2), Some(Value::Float(1.5)));
        assert_eq!(find(LATENCY_MIN_RATE), Some(Value::Int(105)));
        assert_eq!(find(LATENCY_MAX_RATE), Some(Value::Int(95)));
    }

    #[test]
    fn formats_are_only_read_when_they_name_a_rate() {
        let raw = stereo();
        assert_eq!(sample_rate(Pod::from_bytes(&raw).unwrap()), None);
    }
}
