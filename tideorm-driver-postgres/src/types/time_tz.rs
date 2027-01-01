use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::error::BoxDynError;
use crate::types::jiff::{parse_text, time_from_micros};
use crate::types::Type;
use crate::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef, Postgres};
use byteorder::{BigEndian, ReadBytesExt};
use jiff::civil::Time;
use jiff::tz::Offset;
use std::io::Cursor;

/// Represents a moment of time, in a specified timezone.
///
/// # Warning
///
/// `PgTimeTz` provides `TIMETZ` and is supported only for reading from legacy databases.
/// [PostgreSQL recommends] to use `TIMESTAMPTZ` instead.
///
/// [PostgreSQL recommends]: https://wiki.postgresql.org/wiki/Don't_Do_This#Don.27t_use_timetz
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct PgTimeTz<T = Time, O = Offset> {
    pub time: T,
    pub offset: O,
}

impl<T, O> PgHasArrayType for PgTimeTz<T, O> {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::TIMETZ_ARRAY
    }
}

impl Type<Postgres> for PgTimeTz<Time, Offset> {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::TIMETZ
    }
}

impl Encode<'_, Postgres> for PgTimeTz<Time, Offset> {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        let _: IsNull = <Time as Encode<'_, Postgres>>::encode(self.time, buf)?;
        // OFFSET is encoded as the seconds west of UTC
        let _: IsNull = <i32 as Encode<'_, Postgres>>::encode(-self.offset.seconds(), buf)?;

        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        size_of::<i64>() + size_of::<i32>()
    }
}

impl<'r> Decode<'r, Postgres> for PgTimeTz<Time, Offset> {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        let (time, east) = match value.format() {
            PgValueFormat::Binary => {
                let mut buf = Cursor::new(value.as_bytes()?);

                // TIME is encoded as the microseconds since midnight
                let time = time_from_micros(buf.read_i64::<BigEndian>()?)?;

                // OFFSET is encoded as the seconds west of UTC
                (time, buf.read_i32::<BigEndian>()?.checked_neg())
            }

            PgValueFormat::Text => {
                // the timestamp parser reads the offset, its seconds too, on a date of no meaning
                let (at, offset) = parse_text(&format!("2001-07-08 {}", value.as_str()?))?;
                (at.time(), Some(offset.unwrap_or(0)))
            }
        };
        let offset = east
            .and_then(|seconds| Offset::from_seconds(seconds).ok())
            .ok_or("server returned an out-of-range offset for `TIMETZ`")?;
        Ok(PgTimeTz { time, offset })
    }
}
