use super::{datetime_from_micros, out_of_range, parse_text, representable, EPOCH};
use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::error::BoxDynError;
use crate::types::decoded::timestamp_text;
use crate::types::Type;
use crate::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef, Postgres};
use jiff::civil::DateTime;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

/// PostgreSQL's epoch in seconds after the Unix epoch.
const EPOCH_SECONDS: i64 = 946_684_800;

impl Type<Postgres> for DateTime {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::TIMESTAMP
    }
}

impl Type<Postgres> for Timestamp {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::TIMESTAMPTZ
    }
}

impl PgHasArrayType for DateTime {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::TIMESTAMP_ARRAY
    }
}

impl PgHasArrayType for Timestamp {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::TIMESTAMPTZ_ARRAY
    }
}

impl Encode<'_, Postgres> for DateTime {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        // TIMESTAMP is encoded as the microseconds since the epoch
        let since_epoch = self.duration_since(EPOCH.at(0, 0, 0, 0));

        Encode::<Postgres>::encode(i64::try_from(since_epoch.as_micros())?, buf)
    }

    fn size_hint(&self) -> usize {
        size_of::<i64>()
    }
}

impl<'r> Decode<'r, Postgres> for DateTime {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        let value = representable(value)?;
        Ok(match value.format() {
            PgValueFormat::Binary => {
                // TIMESTAMP is encoded as the microseconds since the epoch
                let us = Decode::<Postgres>::decode(value)?;
                datetime_from_micros(us).ok_or_else(|| {
                    out_of_range("TIMESTAMP", &timestamp_text(us, ""), DateTime::MAX)
                })?
            }

            // a `TIMESTAMPTZ` prints in the session's time zone; read as UTC, as in binary
            PgValueFormat::Text => match parse_text(value.as_str()?)? {
                (at, Some(offset)) => at.checked_sub(SignedDuration::from_secs(offset.into()))?,
                (at, None) => at,
            },
        })
    }
}

impl Encode<'_, Postgres> for Timestamp {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        // TIMESTAMPTZ is encoded as the microseconds since the epoch, in UTC
        let since_epoch = self.as_duration() - SignedDuration::from_secs(EPOCH_SECONDS);

        Encode::<Postgres>::encode(i64::try_from(since_epoch.as_micros())?, buf)
    }

    fn size_hint(&self) -> usize {
        size_of::<i64>()
    }
}

impl<'r> Decode<'r, Postgres> for Timestamp {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        let value = representable(value)?;
        match value.format() {
            PgValueFormat::Binary => {
                let us: i64 = Decode::<Postgres>::decode(value)?;
                timestamp_from_micros(us).ok_or_else(|| {
                    out_of_range("TIMESTAMPTZ", &timestamp_text(us, "+00"), Timestamp::MAX)
                })
            }

            // the offset of the session's time zone it printed in
            PgValueFormat::Text => {
                let text = value.as_str()?;
                let (at, offset) = parse_text(text)?;
                Offset::from_seconds(offset.unwrap_or(0))?
                    .to_timestamp(at)
                    .map_err(|_| out_of_range("TIMESTAMPTZ", text, Timestamp::MAX))
            }
        }
    }
}

/// The moment `us` microseconds after 2000-01-01 00:00:00 UTC, or `None` past the range of a
/// [`Timestamp`], which ends a day before a [`DateTime`]'s.
pub(crate) fn timestamp_from_micros(us: i64) -> Option<Timestamp> {
    Timestamp::from_microsecond(us.checked_add(EPOCH_SECONDS * 1_000_000)?).ok()
}
