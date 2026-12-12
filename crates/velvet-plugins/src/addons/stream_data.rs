//! Only the signals used for sampling and ranking survive deserialization.
//! Never materialize streamData, NZB URLs, server logins or tracker lists.
use super::{
    Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor, de, drain_map, drain_seq,
};

#[derive(Default)]
pub(super) enum Signal {
    #[default]
    Absent,
    NonemptyString,
    AioStreams,
    Usenet,
    Bool(bool),
    NonemptyArray,
}

impl Signal {
    pub(super) fn is_string(&self) -> bool {
        matches!(self, Self::NonemptyString | Self::AioStreams | Self::Usenet)
    }
}

impl<'de> Deserialize<'de> for Signal {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Signal;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Signal, E> {
                Ok(Signal::Bool(v))
            }
            fn visit_str<E>(self, v: &str) -> Result<Signal, E> {
                Ok(match v {
                    "" => Signal::Absent,
                    "aiostreams" => Signal::AioStreams,
                    "usenet" => Signal::Usenet,
                    _ => Signal::NonemptyString,
                })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Signal, A::Error> {
                if seq.next_element::<IgnoredAny>()?.is_none() {
                    return Ok(Signal::Absent);
                }
                drain_seq(seq)?;
                Ok(Signal::NonemptyArray)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Signal, A::Error> {
                drain_map(map).map(|_| Signal::Absent)
            }
            fn visit_unit<E>(self) -> Result<Signal, E> {
                Ok(Signal::Absent)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Signal, E> {
                Ok(Signal::Absent)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Signal, E> {
                Ok(Signal::Absent)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Signal, E> {
                Ok(Signal::Absent)
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct StreamData {
    usenet: bool,
    service: Service,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Service {
    aiostreams: bool,
    cached: Option<bool>,
}

impl StreamData {
    pub(super) fn link_hint(self, name_hint: Option<bool>) -> Option<bool> {
        // AIOStreams 2.39 labels its own swarm downloads "debrid" and
        // can call them cached on seeder count alone. Even a formatted
        // lightning bolt must not make one eligible for automatic play.
        if self.service.aiostreams && !self.usenet {
            Some(false)
        } else {
            self.service.cached.or(name_hint)
        }
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum Field {
    Type,
    Service,
    Id,
    Cached,
    #[serde(other)]
    Other,
}

// Like the outer decoder, tolerate wrong types and keep the last duplicate.
// The two object levels deliberately accept different keys.
trait Object: Default {
    fn field<'de, A: MapAccess<'de>>(&mut self, key: Field, map: &mut A) -> Result<(), A::Error>;
}

impl Object for StreamData {
    fn field<'de, A: MapAccess<'de>>(&mut self, key: Field, map: &mut A) -> Result<(), A::Error> {
        match key {
            Field::Type => self.usenet = matches!(map.next_value()?, Signal::Usenet),
            Field::Service => self.service = map.next_value::<LenientObject<Service>>()?.0,
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

impl Object for Service {
    fn field<'de, A: MapAccess<'de>>(&mut self, key: Field, map: &mut A) -> Result<(), A::Error> {
        match key {
            Field::Id => self.aiostreams = matches!(map.next_value()?, Signal::AioStreams),
            Field::Cached => {
                self.cached = match map.next_value()? {
                    Signal::Bool(value) => Some(value),
                    _ => None,
                }
            }
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

pub(super) struct LenientObject<T>(pub(super) T);

impl<'de, T: Object> Deserialize<'de> for LenientObject<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(T);
        impl<'de, T: Object> Visitor<'de> for V<T> {
            type Value = T;
            super::lenient_visitor!(T);
            fn visit_i64<E>(self, _: i64) -> Result<T, E> {
                Ok(self.0)
            }
            fn visit_u64<E>(self, _: u64) -> Result<T, E> {
                Ok(self.0)
            }
            fn visit_f64<E>(self, _: f64) -> Result<T, E> {
                Ok(self.0)
            }
            fn visit_str<E>(self, _: &str) -> Result<T, E> {
                Ok(self.0)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<T, A::Error> {
                drain_seq(seq).map(|_| self.0)
            }
            fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<T, A::Error> {
                while let Some(key) = map.next_key()? {
                    self.0.field(key, &mut map)?;
                }
                Ok(self.0)
            }
        }
        d.deserialize_any(V(T::default())).map(Self)
    }
}
