use std::fmt;

use jiff::civil::{Date, DateTime, Time};
use jiff::SignedDuration;

use crate::error::BoxDynError;
use crate::PgValueRef;

mod date;
mod datetime;
mod time;

pub(crate) use datetime::timestamp_from_micros;

/// Microseconds in a day: `TIME '24:00:00'`, the one `TIME` value past every [`Time`].
pub(crate) const MICROS_PER_DAY: i64 = 86_400_000_000;

/// PostgreSQL's epoch, 2000-01-01, which its dates and timestamps count from.
const EPOCH: Date = Date::constant(2000, 1, 1);

/// The year (0 for 1 BC), month and day `days` after 2000-01-01. PostgreSQL's years reach far
/// past 9999, the last one a [`Date`] holds.
pub(crate) fn year_month_day(days: i64) -> (i64, i64, i64) {
    // counted from 0000-03-01, so a leap day ends its year, in eras of 400 years
    let days = days + 730_425;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    // 0 is March
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let (month, next_year) = if month < 10 {
        (month + 3, 0)
    } else {
        (month - 9, 1)
    };
    (era * 400 + year + next_year, month, day)
}

/// The date `days` after 2000-01-01, or `None` past the years a [`Date`] holds.
pub(crate) fn date_from_days(days: i64) -> Option<Date> {
    let (year, month, day) = year_month_day(days);
    Date::new(
        year.try_into().ok()?,
        month.try_into().ok()?,
        day.try_into().ok()?,
    )
    .ok()
}

/// The date and time `us` microseconds after 2000-01-01 00:00:00, or `None` past the years a
/// [`DateTime`] holds.
pub(crate) fn datetime_from_micros(us: i64) -> Option<DateTime> {
    let date = date_from_days(us.div_euclid(MICROS_PER_DAY))?;
    let time = time_from_micros(us.rem_euclid(MICROS_PER_DAY)).ok()?;
    Some(date.to_datetime(time))
}

/// The [`Time`] `us` microseconds after midnight, refusing `24:00:00` rather than wrapping it
/// round to midnight.
pub(crate) fn time_from_micros(us: i64) -> Result<Time, BoxDynError> {
    if us == MICROS_PER_DAY {
        return Err("TIME '24:00:00' has no `Time` equivalent".into());
    }
    Time::midnight()
        .checked_add(SignedDuration::from_micros(us))
        .map_err(|_| format!("TIME of {us} microseconds after midnight is out of range").into())
}

/// A PostgreSQL date, time or timestamp no Rust date or time type can hold: a `DATE` or
/// timestamp holding `infinity` or `-infinity`, or `TIME '24:00:00'`.
///
/// The jiff decoders return it as their error, so a caller can tell it from other decode
/// failures; [`PgValueRef::decode_lossless`] reads such a value as its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgUnrepresentableMoment {
    pub(crate) type_name: &'static str,
    pub(crate) value: &'static str,
}

impl PgUnrepresentableMoment {
    /// The value's type: `DATE`, `TIME`, `TIMESTAMP` or `TIMESTAMPTZ`.
    pub fn type_name(&self) -> &'static str {
        self.type_name
    }

    /// The value as PostgreSQL prints it: `infinity`, `-infinity` or `24:00:00`.
    pub fn value(&self) -> &'static str {
        self.value
    }
}

impl fmt::Display for PgUnrepresentableMoment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} '{}' has no Rust date or time equivalent",
            self.type_name, self.value
        )
    }
}

impl std::error::Error for PgUnrepresentableMoment {}

/// `value`, unless it is a moment no jiff type can hold.
fn representable(value: PgValueRef<'_>) -> Result<PgValueRef<'_>, PgUnrepresentableMoment> {
    match value.unrepresentable_moment() {
        Some(moment) => Err(moment),
        None => Ok(value),
    }
}

/// A `DATE`, `TIMESTAMP`, `TIMESTAMPTZ` or dated `TIMETZ` as PostgreSQL prints it in the ISO
/// style the connection sets: a year of four digits or more, the time and the offset (`+05`,
/// `-04:56:02`) if any, then ` BC` for a year before 1. The moment as written, and its offset in
/// seconds.
pub(super) fn parse_text(text: &str) -> Result<(DateTime, Option<i32>), BoxDynError> {
    let (text, bc) = match text.strip_suffix(" BC") {
        Some(text) => (text, true),
        None => (text, false),
    };
    let (date, rest) = text.split_once(' ').unwrap_or((text, ""));
    let mut fields = date.splitn(3, '-').map(str::parse::<i32>);
    let mut field = || fields.next().unwrap_or(Ok(0));
    let (year, month, day) = (field()?, field()?, field()?);
    // 1 BC is the year 0
    let year = if bc { 1 - year } else { year };
    let date = i16::try_from(year)
        .ok()
        .and_then(|year| Date::new(year, month.try_into().ok()?, day.try_into().ok()?).ok())
        .ok_or_else(|| format!("invalid date {date:?}: a `Date` ends at {}", Date::MAX))?;

    let (time, offset) = match rest.find(['+', '-']) {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let time = match time {
        "" => Time::midnight(),
        time => Time::strptime("%H:%M:%S%.f", time)?,
    };
    let offset = match offset.split_at_checked(1) {
        Some((sign, offset)) => {
            let mut seconds = 0;
            for (part, unit) in offset.split(':').zip([3600, 60, 1]) {
                seconds += part.parse::<i32>()? * unit;
            }
            Some(if sign == "-" { -seconds } else { seconds })
        }
        None => None,
    };
    Ok((date.to_datetime(time), offset))
}

/// The error for a `DATE` or timestamp, `text`, past the range of the jiff type that ends at
/// `last`.
fn out_of_range(type_name: &str, text: &str, last: impl fmt::Display) -> BoxDynError {
    format!("{type_name} '{text}' is outside the range of its Rust type, which ends at {last}")
        .into()
}

#[cfg(test)]
#[path = "../../../tests/unit/types_jiff_tests.rs"]
mod tests;
