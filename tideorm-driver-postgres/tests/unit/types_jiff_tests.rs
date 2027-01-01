use jiff::civil::{date, time, Date, DateTime, Time};
use jiff::tz::Offset;
use jiff::Timestamp;

use super::{year_month_day, MICROS_PER_DAY};
use crate::decode::Decode;
use crate::test_support::{binary, encoded, text};
use crate::types::{PgTimeTz, PgUnrepresentableMoment};
use crate::{PgTypeInfo, Postgres};

fn decode_error<T: for<'r> Decode<'r, Postgres>>(bytes: &[u8], type_info: PgTypeInfo) -> String {
    match T::decode(binary(bytes, type_info)) {
        Ok(_) => panic!("decoding {bytes:?} should fail"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn infinite_dates_are_errors() {
    let infinity = i32::MAX.to_be_bytes();
    let minus_infinity = i32::MIN.to_be_bytes();

    assert_eq!(
        decode_error::<Date>(&infinity, PgTypeInfo::DATE),
        "DATE 'infinity' has no Rust date or time equivalent"
    );
    assert_eq!(
        decode_error::<Date>(&minus_infinity, PgTypeInfo::DATE),
        "DATE '-infinity' has no Rust date or time equivalent"
    );
    let error = Date::decode(binary(&infinity, PgTypeInfo::DATE)).unwrap_err();
    assert_eq!(
        error.downcast_ref::<PgUnrepresentableMoment>(),
        Some(&PgUnrepresentableMoment {
            type_name: "DATE",
            value: "infinity"
        })
    );
}

#[test]
fn infinite_timestamps_are_errors() {
    let infinity = i64::MAX.to_be_bytes();
    let minus_infinity = i64::MIN.to_be_bytes();

    assert_eq!(
        decode_error::<DateTime>(&infinity, PgTypeInfo::TIMESTAMP),
        "TIMESTAMP 'infinity' has no Rust date or time equivalent"
    );
    assert_eq!(
        decode_error::<Timestamp>(&minus_infinity, PgTypeInfo::TIMESTAMPTZ),
        "TIMESTAMPTZ '-infinity' has no Rust date or time equivalent"
    );
    assert_eq!(
        decode_error::<DateTime>(&(i64::MAX - 1).to_be_bytes(), PgTypeInfo::TIMESTAMP),
        "TIMESTAMP '294277-01-09 04:00:54.775806' is outside the range of its Rust type, which \
         ends at 9999-12-31T23:59:59.999999999"
    );
}

#[test]
fn finite_dates_and_timestamps_still_decode() {
    let day = Date::decode(binary(&(-1i32).to_be_bytes(), PgTypeInfo::DATE)).unwrap();
    assert_eq!(day, date(1999, 12, 31));

    let micros = 1_500_000i64.to_be_bytes();
    let timestamp = DateTime::decode(binary(&micros, PgTypeInfo::TIMESTAMP)).unwrap();
    assert_eq!(timestamp, date(2000, 1, 1).at(0, 0, 1, 500_000_000));
}

#[test]
fn time_at_twenty_four_hours_is_an_error() {
    let end_of_day = MICROS_PER_DAY.to_be_bytes();

    assert_eq!(
        decode_error::<Time>(&end_of_day, PgTypeInfo::TIME),
        "TIME '24:00:00' has no Rust date or time equivalent"
    );
    assert_eq!(
        decode_error::<Time>(&(-1i64).to_be_bytes(), PgTypeInfo::TIME),
        "TIME of -1 microseconds after midnight is out of range"
    );

    let mut with_offset = end_of_day.to_vec();
    with_offset.extend_from_slice(&0i32.to_be_bytes());
    assert_eq!(
        decode_error::<PgTimeTz<Time, Offset>>(&with_offset, PgTypeInfo::TIMETZ),
        "TIME '24:00:00' has no `Time` equivalent"
    );
}

#[test]
fn the_last_microsecond_of_the_day_still_decodes() {
    let micros = (MICROS_PER_DAY - 1).to_be_bytes();
    let time = Time::decode(binary(&micros, PgTypeInfo::TIME)).unwrap();

    assert_eq!(time, Time::constant(23, 59, 59, 999_999_000));
}

/// Dates and timestamps read from text as PostgreSQL prints them: before year 1 (` BC`), and in
/// a time zone whose offset has seconds (local mean time before 1883).
#[test]
fn dates_and_timestamps_read_from_text_in_every_form() {
    let read_date =
        |text_value: &str| Date::decode(text(text_value, PgTypeInfo::DATE)).expect(text_value);
    assert_eq!(read_date("2024-03-10"), date(2024, 3, 10));
    assert_eq!(read_date("0044-03-15 BC"), date(-43, 3, 15));
    assert_eq!(read_date("9999-12-31"), Date::MAX);

    let stamp = |text_value: &str| {
        DateTime::decode(text(text_value, PgTypeInfo::TIMESTAMP)).expect(text_value)
    };
    assert_eq!(
        stamp("2024-06-15 12:34:56.123456"),
        date(2024, 6, 15).at(12, 34, 56, 123_456_000)
    );
    assert_eq!(
        stamp("0001-01-01 00:00:00 BC"),
        date(0, 1, 1).at(0, 0, 0, 0)
    );
    assert_eq!(
        stamp("9999-12-31 23:59:59"),
        date(9999, 12, 31).at(23, 59, 59, 0)
    );

    for (text_value, utc) in [
        (
            "2024-03-10 08:00:00+05:30",
            date(2024, 3, 10).at(2, 30, 0, 0),
        ),
        (
            "1850-01-01 00:00:00-04:56:02",
            date(1850, 1, 1).at(4, 56, 2, 0),
        ),
        (
            "0044-03-15 12:00:00+00 BC",
            date(-43, 3, 15).at(12, 0, 0, 0),
        ),
        ("2024-11-03 01:30:00-04", date(2024, 11, 3).at(5, 30, 0, 0)),
    ] {
        let value = || text(text_value, PgTypeInfo::TIMESTAMPTZ);
        let read = Timestamp::decode(value()).expect(text_value);
        assert_eq!(read, Offset::UTC.to_timestamp(utc).unwrap(), "{text_value}");
        assert_eq!(DateTime::decode(value()).unwrap(), utc, "{text_value}");
    }

    // a year past jiff's range is an error, as in binary
    for bad in [
        "12000-01-01 00:00:00",
        "294276-12-31 23:59:59",
        "2024-13-01",
        "2024-01-01 BC BC",
        "abc",
        "2024-01-01 25:00:00",
    ] {
        assert!(
            DateTime::decode(text(bad, PgTypeInfo::TIMESTAMP)).is_err(),
            "{bad}"
        );
    }
}

/// The end of year 9999 is a common "never": a `DateTime` holds it, a `Timestamp` does not, and
/// says so instead of reading as another moment.
#[test]
fn the_end_of_year_9999_is_past_a_timestamp() {
    let end = date(9999, 12, 31).at(23, 59, 59, 0);
    let bytes = encoded(&end);
    let read = DateTime::decode(binary(&bytes, PgTypeInfo::TIMESTAMP)).unwrap();
    assert_eq!(read, end);

    let expected = "TIMESTAMPTZ '9999-12-31 23:59:59+00' is outside the range of its Rust type, \
                    which ends at 9999-12-30T22:00:00.999999999Z";
    assert_eq!(
        decode_error::<Timestamp>(&bytes, PgTypeInfo::TIMESTAMPTZ),
        expected
    );
    let error = Timestamp::decode(text("9999-12-31 23:59:59+00", PgTypeInfo::TIMESTAMPTZ))
        .unwrap_err()
        .to_string();
    assert_eq!(error, expected);

    let last = "9999-12-30T22:00:00Z".parse::<Timestamp>().unwrap();
    let read = Timestamp::decode(binary(&encoded(&last), PgTypeInfo::TIMESTAMPTZ)).unwrap();
    assert_eq!(read, last);
}

/// The days of every year a `Date` holds, one by one, against jiff's own calendar.
#[test]
fn days_become_the_dates_they_count_to() {
    let mut day = Date::MIN;
    loop {
        let bytes = encoded(&day);
        let days = i32::from_be_bytes(bytes.as_slice().try_into().unwrap());
        let expected = (
            i64::from(day.year()),
            i64::from(day.month()),
            i64::from(day.day()),
        );
        assert_eq!(year_month_day(days.into()), expected);
        match day.tomorrow() {
            Ok(tomorrow) => day = tomorrow,
            Err(_) => break,
        }
    }
    // PostgreSQL's first date, Julian day 0, and its last
    assert_eq!(year_month_day(-2_451_545), (-4713, 11, 24));
    assert_eq!(year_month_day(2_145_031_948), (5_874_897, 12, 31));
}

/// A moment is sent to the microsecond, cut toward PostgreSQL's epoch.
#[test]
fn a_moment_is_cut_to_the_microsecond() {
    for (text_value, micros) in [
        ("2000-01-01T00:00:00.000001999Z", 1_i64),
        ("1999-12-31T23:59:59.999998001Z", -1),
        ("1999-12-31T23:59:59.999999999Z", 0),
        ("1969-12-31T23:59:59.5Z", -946_684_800_500_000),
    ] {
        let at: Timestamp = text_value.parse().unwrap();
        assert_eq!(encoded(&at), micros.to_be_bytes(), "{text_value}");
        let civil = Offset::UTC.to_datetime(at);
        assert_eq!(encoded(&civil), micros.to_be_bytes(), "{text_value}");
    }
}

/// A `TIMETZ` reads from text with an offset of seconds, as it does from binary.
#[test]
fn a_time_with_an_offset_of_seconds_reads_from_text_and_binary() {
    for (text_value, seconds) in [
        ("12:00:00-04:56:02", -17_762),
        ("12:00:00+05:30", 19_800),
        ("12:00:00+14", 50_400),
    ] {
        let expected = PgTimeTz {
            time: time(12, 0, 0, 0),
            offset: Offset::from_seconds(seconds).unwrap(),
        };
        let read = PgTimeTz::<Time, Offset>::decode(text(text_value, PgTypeInfo::TIMETZ));
        assert_eq!(read.expect(text_value), expected);

        let bytes = encoded(&expected);
        // the seconds west of UTC
        assert_eq!(bytes[8..], (-seconds).to_be_bytes());
        let read = PgTimeTz::<Time, Offset>::decode(binary(&bytes, PgTypeInfo::TIMETZ));
        assert_eq!(read.unwrap(), expected);
    }
}
