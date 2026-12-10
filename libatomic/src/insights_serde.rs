//! How InsightsService's report messages read `atomic-insights`' reports.
//!
//! The reports serialize an instant as an RFC 3339 string; the contract
//! carries it as a `google.protobuf.Timestamp`. The messages are filled from
//! the reports through serde, so their instants take this adapter.

/// `Option<Timestamp>` ↔ an optional RFC 3339 string.
pub mod instant {
    use chrono::{DateTime, SecondsFormat, Utc};
    use prost_types::Timestamp;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &Option<Timestamp>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value.as_ref().and_then(|at| {
            DateTime::<Utc>::from_timestamp(at.seconds, u32::try_from(at.nanos).ok()?)
        }) {
            Some(at) => serializer.serialize_some(&at.to_rfc3339_opts(SecondsFormat::AutoSi, true)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Timestamp>, D::Error> {
        let Some(text) = Option::<String>::deserialize(deserializer)? else {
            return Ok(None);
        };
        let at = DateTime::parse_from_rfc3339(&text)
            .map_err(|error| serde::de::Error::custom(format!("instant '{text}': {error}")))?
            .with_timezone(&Utc);
        Ok(Some(Timestamp {
            seconds: at.timestamp(),
            // A leap second reads as a full extra second of nanos; a
            // Timestamp has no such thing, so it is held at the last
            // nanosecond of the second it belongs to.
            nanos: at.timestamp_subsec_nanos().min(999_999_999) as i32,
        }))
    }
}
