use crate::value::ValueRef;
use crate::{
    decode::Decode,
    encode::{Encode, IsNull},
    error::BoxDynError,
    type_info::DataType,
    types::{timestamp_at, Type},
    Sqlite, SqliteArgumentsBuffer, SqliteTypeInfo, SqliteValueRef,
};
use jiff::civil::{Date, DateTime, Time};
use jiff::fmt::strtime::BrokenDownTime;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

const UNIX_EPOCH: DateTime = DateTime::constant(1970, 1, 1, 0, 0, 0, 0);

impl Type<Sqlite> for Timestamp {
    fn type_info() -> SqliteTypeInfo {
        SqliteTypeInfo(DataType::Datetime)
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        <DateTime as Type<Sqlite>>::compatible(ty)
    }
}

impl Type<Sqlite> for DateTime {
    fn type_info() -> SqliteTypeInfo {
        SqliteTypeInfo(DataType::Datetime)
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        matches!(
            ty.0,
            DataType::Datetime
                | DataType::Text
                | DataType::Integer
                | DataType::Int4
                | DataType::Float
        )
    }
}

impl Type<Sqlite> for Date {
    fn type_info() -> SqliteTypeInfo {
        SqliteTypeInfo(DataType::Date)
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        matches!(ty.0, DataType::Date | DataType::Text)
    }
}

impl Type<Sqlite> for Time {
    fn type_info() -> SqliteTypeInfo {
        SqliteTypeInfo(DataType::Time)
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        matches!(ty.0, DataType::Time | DataType::Text)
    }
}

/// The format of a fraction of a second: 3, 6 or 9 digits, or none when it is zero. SQLite
/// compares the text, so a value must always be written the way stored rows hold it.
fn fraction(nanoseconds: i32) -> &'static str {
    match nanoseconds {
        0 => "",
        n if n % 1_000_000 == 0 => "%.3f",
        n if n % 1_000 == 0 => "%.6f",
        _ => "%.9f",
    }
}

impl Encode<'_, Sqlite> for Timestamp {
    fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
        let format = format!("%FT%T{}%:z", fraction(self.subsec_nanosecond()));
        Encode::<Sqlite>::encode(self.strftime(&format).to_string(), buf)
    }
}

impl Encode<'_, Sqlite> for DateTime {
    fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
        let format = format!("%F %T{}", fraction(self.subsec_nanosecond()));
        Encode::<Sqlite>::encode(self.strftime(&format).to_string(), buf)
    }
}

impl Encode<'_, Sqlite> for Date {
    fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
        Encode::<Sqlite>::encode(self.strftime("%F").to_string(), buf)
    }
}

impl Encode<'_, Sqlite> for Time {
    fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
        let format = format!("%T{}", fraction(self.subsec_nanosecond()));
        Encode::<Sqlite>::encode(self.strftime(&format).to_string(), buf)
    }
}

impl<'r> Decode<'r, Sqlite> for Timestamp {
    fn decode(value: SqliteValueRef<'r>) -> Result<Self, BoxDynError> {
        let (at, offset) = decode_datetime(&value)?;
        timestamp_at(at, offset)
    }
}

/// The date and time a value holds as it is written, and its offset from UTC.
fn decode_datetime(value: &SqliteValueRef<'_>) -> Result<(DateTime, Offset), BoxDynError> {
    let at = match value.type_info().0 {
        DataType::Text => decode_datetime_from_text(value.text_borrowed()?),
        DataType::Int4 | DataType::Integer => {
            decode_datetime_from_int(value.int64()?).map(|at| (at, Offset::UTC))
        }
        DataType::Float => decode_datetime_from_float(value.double()?).map(|at| (at, Offset::UTC)),

        _ => None,
    };

    match at {
        Some(at) => Ok(at),
        None => Err(format!("invalid datetime: {}", value.text_borrowed()?).into()),
    }
}

/// `text` read by the first of `formats` that fits its start, and the offset from UTC written
/// after it.
fn parse_text(formats: &[&str], text: &str) -> Option<(BrokenDownTime, Offset)> {
    formats.iter().find_map(|format| {
        let (at, read) = BrokenDownTime::parse_prefix(format, text).ok()?;
        let offset = match text.get(read..)?.trim_start() {
            "" | "Z" | "z" => Offset::UTC,
            offset => ["%:z", "%z"]
                .iter()
                .find_map(|format| BrokenDownTime::parse(format, offset).ok()?.offset())?,
        };
        Some((at, offset))
    })
}

pub(super) fn decode_datetime_from_text(value: &str) -> Option<(DateTime, Offset)> {
    let formats = ["%F %T%.f", "%FT%T%.f", "%Ft%T%.f", "%F %R", "%FT%R"];
    let (at, offset) = parse_text(&formats, value)?;
    Some((at.to_datetime().ok()?, offset))
}

pub(super) fn decode_datetime_from_int(value: i64) -> Option<DateTime> {
    UNIX_EPOCH
        .checked_add(SignedDuration::from_secs(value))
        .ok()
}

pub(super) fn decode_datetime_from_float(value: f64) -> Option<DateTime> {
    // the Unix epoch, 2440587.5 Julian days, in milliseconds
    const UNIX_EPOCH_MS: i64 = 210_866_760_000_000;
    // to the millisecond, as SQLite reads one: a double holds no finer part of a Julian day
    let ms = (value * 86_400_000.0 + 0.5).floor();
    if !ms.is_finite() {
        return None;
    }
    // saturates past `i64`'s range, which no date reaches
    #[allow(clippy::cast_possible_truncation)]
    let ms = ms as i64;
    UNIX_EPOCH
        .checked_add(SignedDuration::from_millis(ms.checked_sub(UNIX_EPOCH_MS)?))
        .ok()
}

impl<'r> Decode<'r, Sqlite> for DateTime {
    fn decode(value: SqliteValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(decode_datetime(&value)?.0)
    }
}

impl<'r> Decode<'r, Sqlite> for Date {
    fn decode(value: SqliteValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(Date::strptime("%F", value.text_borrowed()?)?)
    }
}

impl<'r> Decode<'r, Sqlite> for Time {
    fn decode(value: SqliteValueRef<'r>) -> Result<Self, BoxDynError> {
        let value = value.text_borrowed()?;
        decode_time_from_text(value).ok_or_else(|| format!("invalid time: {value}").into())
    }
}

/// A time of day; an offset after it is read and left out.
pub(super) fn decode_time_from_text(value: &str) -> Option<Time> {
    parse_text(&["%T%.f", "%R"], value)?.0.to_time().ok()
}

#[cfg(test)]
#[path = "../../tests/unit/types_jiff_tests.rs"]
mod tests;
