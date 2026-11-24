//! Stream a ChatGPT container; the budget is per message, never per export/session.
use crate::error::IoContext;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::Deserializer;
use serde_json::Value;
use std::{fmt, fs::File, io::BufReader, path::Path};

struct Header;
impl<'de> Visitor<'de> for Header {
    type Value = String;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("conversation object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<String, A::Error> {
        let mut id = String::new();
        while let Some(key) = map.next_key::<String>()? {
            if key == "conversation_id" {
                id = map.next_value()?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(id)
    }
}
struct Records<'a, F>(&'a mut F);
impl<'de, F: FnMut(String, Value)> DeserializeSeed<'de> for Records<'_, F> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<(), D::Error> {
        de.deserialize_map(self)
    }
}
impl<'de, F: FnMut(String, Value)> Visitor<'de> for Records<'_, F> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("message mapping")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            let value = map.next_value::<Value>()?;
            // One native record is released before reading the next.
            (self.0)(key, value);
        }
        Ok(())
    }
}
struct Container<'a, F>(&'a mut F);
impl<'de, F: FnMut(String, Value)> Visitor<'de> for Container<'_, F> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("conversation object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            if key == "mapping" {
                map.next_value_seed(Records(self.0))?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}
pub(super) fn session(path: &Path) -> crate::Result<String> {
    let mut de = serde_json::Deserializer::from_reader(BufReader::new(File::open(path).at(path)?));
    let id = de.deserialize_map(Header)?;
    de.end()?;
    Ok(id)
}
pub(super) fn records(path: &Path, mut out: impl FnMut(String, Value)) -> crate::Result<()> {
    let mut de = serde_json::Deserializer::from_reader(BufReader::new(File::open(path).at(path)?));
    de.deserialize_map(Container(&mut out))?;
    de.end()?;
    Ok(())
}
