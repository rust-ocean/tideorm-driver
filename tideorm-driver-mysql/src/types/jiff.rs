use bytes::Buf;
use driver_core::database::Database;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::error::{BoxDynError, UnexpectedNullError};
use crate::protocol::text::ColumnType;
use crate::type_info::MySqlTypeInfo;
use crate::types::{timestamp_at, MySqlTime, MySqlTimeSign, Type};
use crate::{MySql, MySqlValueFormat, MySqlValueRef};

/// Timestamps are sent as the UTC `DATETIME` they hold: MariaDB turns a
/// `TIMESTAMP` parameter outside that type's range (1970 to 2038, or 2106 from
/// 11.5) into NULL, even for a `DATETIME` column. Both types share one wire
/// format, so MySQL stores the same value either way.
impl Type<MySql> for Timestamp {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Datetime)
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        <DateTime as Type<MySql>>::compatible(ty)
    }
}

/// Note: assumes the connection's `time_zone` is set to `+00:00` (UTC).
impl Encode<'_, MySql> for Timestamp {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        Encode::<MySql>::encode(Offset::UTC.to_datetime(*self), buf)
    }
}

/// Note: assumes the connection's `time_zone` is set to `+00:00` (UTC).
impl<'r> Decode<'r, MySql> for Timestamp {
    fn decode(value: MySqlValueRef<'r>) -> Result<Self, BoxDynError> {
        timestamp_at(Decode::<MySql>::decode(value)?, Offset::UTC)
    }
}

impl Type<MySql> for Time {
    fn type_info() -> MySqlTypeInfo {
        MySqlTime::type_info()
    }
}

impl Encode<'_, MySql> for Time {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        let len = time_encoded_len(self);
        buf.push(len);

        // a time of day is not negative
        buf.push(0);

        // Number of days in the interval; always 0 for time-of-day values.
        // https://mariadb.com/kb/en/resultset-row/#teimstamp-binary-encoding
        buf.extend_from_slice(&[0_u8; 4]);

        encode_time(self, len > 8, buf);

        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        time_encoded_len(self) as usize + 1 // plus length byte
    }
}

/// Decode from a `TIME` value.
///
/// ### Errors
/// Returns an error if the `TIME` value is negative or exceeds `23:59:59.999999`.
impl<'r> Decode<'r, MySql> for Time {
    fn decode(value: MySqlValueRef<'r>) -> Result<Self, BoxDynError> {
        MySqlTime::decode(value)?.try_into()
    }
}

impl TryFrom<MySqlTime> for Time {
    type Error = BoxDynError;

    /// Refuses a negative `TIME` and one of 24 hours or more, which are
    /// durations rather than times of day.
    fn try_from(time: MySqlTime) -> Result<Self, Self::Error> {
        if !time.is_valid_time_of_day() {
            return Err(format!("`TIME` value {time} is not a time of day").into());
        }
        Ok(Time::midnight().checked_add(SignedDuration::from(time))?)
    }
}

impl From<MySqlTime> for SignedDuration {
    fn from(time: MySqlTime) -> Self {
        let magnitude = SignedDuration::from_secs(time.whole_seconds().into())
            + SignedDuration::from_micros(time.microseconds().into());
        if time.is_negative() {
            -magnitude
        } else {
            magnitude
        }
    }
}

impl TryFrom<SignedDuration> for MySqlTime {
    type Error = BoxDynError;

    fn try_from(value: SignedDuration) -> Result<Self, Self::Error> {
        let sign = if value.is_negative() {
            MySqlTimeSign::Negative
        } else {
            MySqlTimeSign::Positive
        };

        Ok(MySqlTime::try_from(value.unsigned_abs())?.with_sign(sign))
    }
}

impl Type<MySql> for SignedDuration {
    fn type_info() -> MySqlTypeInfo {
        MySqlTime::type_info()
    }
}

impl<'r> Decode<'r, MySql> for SignedDuration {
    fn decode(value: <MySql as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(MySqlTime::decode(value)?.into())
    }
}

impl Type<MySql> for Date {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Date)
    }
}

impl Encode<'_, MySql> for Date {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.push(4);

        encode_date(self, buf)?;

        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        5
    }
}

impl<'r> Decode<'r, MySql> for Date {
    fn decode(value: MySqlValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.format() {
            MySqlValueFormat::Binary => {
                let buf = value.as_bytes()?;

                // Row decoding should have left the length prefix.
                if buf.is_empty() {
                    return Err("empty buffer".into());
                }

                decode_date(&buf[1..])?.ok_or_else(|| UnexpectedNullError.into())
            }

            MySqlValueFormat::Text => {
                let s = value.as_str()?;
                Date::strptime("%Y-%m-%d", s).map_err(Into::into)
            }
        }
    }
}

impl Type<MySql> for DateTime {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Datetime)
    }

    /// A `TIMESTAMP` reads as the `DATETIME` the session sees: both share one
    /// wire format.
    fn compatible(ty: &MySqlTypeInfo) -> bool {
        matches!(ty.r#type, ColumnType::Datetime | ColumnType::Timestamp)
    }
}

impl Encode<'_, MySql> for DateTime {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        let len = datetime_encoded_len(self);
        buf.push(len);

        encode_date(&self.date(), buf)?;

        if len > 4 {
            encode_time(&self.time(), len > 7, buf);
        }

        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        datetime_encoded_len(self) as usize + 1 // plus length byte
    }
}

impl<'r> Decode<'r, MySql> for DateTime {
    fn decode(value: MySqlValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.format() {
            MySqlValueFormat::Binary => {
                let buf = value.as_bytes()?;

                if buf.is_empty() {
                    return Err("empty buffer".into());
                }

                let len = buf[0];
                let date = decode_date(&buf[1..])?.ok_or(UnexpectedNullError)?;

                let time = if len > 4 {
                    decode_time(len - 4, &buf[5..])?
                } else {
                    Time::midnight()
                };

                Ok(date.to_datetime(time))
            }

            MySqlValueFormat::Text => {
                let s = value.as_str()?;
                DateTime::strptime("%Y-%m-%d %H:%M:%S%.f", s).map_err(Into::into)
            }
        }
    }
}

fn encode_date(date: &Date, buf: &mut Vec<u8>) -> Result<(), BoxDynError> {
    // MySQL keeps years 0 - 9999, and jiff ends at 9999 too
    let year =
        u16::try_from(date.year()).map_err(|_| format!("date out of range for MySQL: {date}"))?;

    buf.extend_from_slice(&year.to_le_bytes());
    buf.push(date.month().cast_unsigned());
    buf.push(date.day().cast_unsigned());

    Ok(())
}

fn decode_date(mut buf: &[u8]) -> Result<Option<Date>, BoxDynError> {
    match buf.len() {
        // MySQL specifies that if there are no bytes, this is all zeros
        0 => Ok(None),
        4.. => {
            let year = buf.get_u16_le();
            let (month, day) = (buf[0], buf[1]);

            // a month or day past `i8` turns negative, which `Date::new` refuses
            i16::try_from(year)
                .ok()
                .and_then(|year| Date::new(year, month.cast_signed(), day.cast_signed()).ok())
                .map(Some)
                .ok_or_else(|| format!("server returned invalid date: {year}/{month}/{day}").into())
        }
        len => Err(format!("expected at least 4 bytes for date, got {len}").into()),
    }
}

fn encode_time(time: &Time, include_micros: bool, buf: &mut Vec<u8>) {
    buf.push(time.hour().cast_unsigned());
    buf.push(time.minute().cast_unsigned());
    buf.push(time.second().cast_unsigned());

    if include_micros {
        buf.extend((time.subsec_nanosecond() / 1000).to_le_bytes());
    }
}

fn decode_time(len: u8, mut buf: &[u8]) -> Result<Time, BoxDynError> {
    // the hour, minute and second, then up to 8 bytes of microseconds
    if !(3..=11).contains(&buf.len()) {
        return Err(format!("expected 3 to 11 bytes for a time, got {}", buf.len()).into());
    }
    let hour = buf.get_u8();
    let minute = buf.get_u8();
    let seconds = buf.get_u8();

    let micros = if len > 3 {
        // microseconds : int<EOF>
        buf.get_uint_le(buf.len())
    } else {
        0
    };

    // an hour, minute or second past `i8` turns negative, which `Time::new` refuses
    i32::try_from(micros)
        .ok()
        .and_then(|micros| micros.checked_mul(1000))
        .and_then(|nanos| {
            let (minute, seconds) = (minute.cast_signed(), seconds.cast_signed());
            Time::new(hour.cast_signed(), minute, seconds, nanos).ok()
        })
        .ok_or_else(|| {
            format!("server returned invalid time: {hour:02}:{minute:02}:{seconds:02}; micros: {micros}").into()
        })
}

#[inline(always)]
fn datetime_encoded_len(at: &DateTime) -> u8 {
    // to save space the packet can be compressed:
    match (at.hour(), at.minute(), at.second(), at.subsec_nanosecond()) {
        // if hour, minutes, seconds and micro_seconds are all 0,
        // length is 4 and no other field is sent
        (0, 0, 0, 0) => 4,

        // if micro_seconds is 0, length is 7
        // and micro_seconds is not sent
        (_, _, _, 0) => 7,

        // otherwise length is 11
        (_, _, _, _) => 11,
    }
}

#[inline(always)]
fn time_encoded_len(time: &Time) -> u8 {
    if time.subsec_nanosecond() == 0 {
        // if micro_seconds is 0, length is 8 and micro_seconds is not sent
        8
    } else {
        // otherwise length is 12
        12
    }
}

#[cfg(test)]
#[path = "../../tests/unit/types_jiff_tests.rs"]
mod tests;
