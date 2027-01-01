use super::*;
use crate::SqliteConnection;
use driver_core::connection::Connection;
use driver_core::query::query;
use driver_core::row::Row;

/// A Julian day reads as the moment SQLite's own `datetime()` reads, to the millisecond, before
/// 1970 too.
#[test]
fn a_julian_day_reads_as_sqlite_reads_it() {
    driver_core::rt::test_block_on(async {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        for moment in [
            "2024-03-10 02:30:00.000",
            "2024-06-15 12:34:56.789",
            "1969-12-31 23:59:59.500",
            "1900-01-01 00:00:00.250",
            "0100-07-04 18:00:00.001",
        ] {
            let row = query::<Sqlite>("SELECT julianday(?1), datetime(julianday(?1), 'subsec')")
                .bind(moment)
                .fetch_one(&mut conn)
                .await
                .unwrap();
            assert_eq!(row.get::<String, _>(1), moment);
            let read: DateTime = row.get(0);
            assert_eq!(read.strftime("%F %T%.3f").to_string(), moment);
            assert_eq!(read.subsec_nanosecond() % 1_000_000, 0, "{moment}");
        }
    });
}

/// SQLite compares the stored text, so a value is written in the one form rows hold: in UTC, and
/// a fraction of a second with 3, 6 or 9 digits.
#[test]
fn values_are_written_in_one_form() {
    driver_core::rt::test_block_on(async {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        for (moment, timestamp, datetime) in [
            (
                "2024-03-01T01:00:00+02:00",
                "2024-02-29T23:00:00+00:00",
                "2024-02-29 23:00:00",
            ),
            (
                "2024-03-01T01:00:00.12Z",
                "2024-03-01T01:00:00.120+00:00",
                "2024-03-01 01:00:00.120",
            ),
            (
                "1969-12-31T23:59:59.0001Z",
                "1969-12-31T23:59:59.000100+00:00",
                "1969-12-31 23:59:59.000100",
            ),
            (
                "0044-03-15T12:00:00.00000005Z",
                "0044-03-15T12:00:00.000000050+00:00",
                "0044-03-15 12:00:00.000000050",
            ),
        ] {
            let moment: Timestamp = moment.parse().unwrap();
            let civil = Offset::UTC.to_datetime(moment);
            let row = query::<Sqlite>("SELECT ?1, ?2, ?3, ?4")
                .bind(moment)
                .bind(civil)
                .bind(civil.date())
                .bind(civil.time())
                .fetch_one(&mut conn)
                .await
                .unwrap();
            assert_eq!(row.get::<String, _>(0), timestamp);
            assert_eq!(row.get::<String, _>(1), datetime);
            let (date, time) = datetime.split_once(' ').unwrap();
            assert_eq!(row.get::<String, _>(2), date);
            assert_eq!(row.get::<String, _>(3), time);

            assert_eq!(row.get::<Timestamp, _>(0), moment);
            assert_eq!(row.get::<DateTime, _>(1), civil);
            assert_eq!(row.get::<Date, _>(2), civil.date());
            assert_eq!(row.get::<Time, _>(3), civil.time());
        }
    });
}

/// Text other programs write reads too, with an offset or none, and nothing after it.
#[test]
fn timestamps_read_from_text_in_every_form() {
    let at =
        |hour, minute, second, nanos| Date::constant(2024, 3, 1).at(hour, minute, second, nanos);
    let east = |seconds| Offset::from_seconds(seconds).unwrap();
    for (text, civil, offset) in [
        ("2024-03-01 10:20:30", at(10, 20, 30, 0), 0),
        ("2024-03-01T10:20:30.5", at(10, 20, 30, 500_000_000), 0),
        ("2024-03-01t10:20:30z", at(10, 20, 30, 0), 0),
        ("2024-03-01 10:20", at(10, 20, 0, 0), 0),
        ("2024-03-01T10:20Z", at(10, 20, 0, 0), 0),
        ("2024-03-01 10:20:30Z", at(10, 20, 30, 0), 0),
        ("2024-03-01T10:20:30+02:00", at(10, 20, 30, 0), 7_200),
        ("2024-03-01 10:20-05:30", at(10, 20, 0, 0), -19_800),
        (
            "2024-03-01 10:20:30.25 +00:00",
            at(10, 20, 30, 250_000_000),
            0,
        ),
        ("2024-03-01T10:20:30+0200", at(10, 20, 30, 0), 7_200),
        ("2024-3-1 9:05:00", at(9, 5, 0, 0), 0),
    ] {
        let expected = Some((civil, east(offset)));
        assert_eq!(decode_datetime_from_text(text), expected, "{text}");
    }
    for text in [
        "2024-03-01",
        "2024-03-01 10",
        "2024-03-01 10:20:99",
        "2024-03-01 25:00:00",
        "2024-03-01 10:20:30 later",
        "2024-03-01T10:20:30[Europe/Paris]",
        "2024-02-30 10:20:30",
        "soon",
    ] {
        assert_eq!(decode_datetime_from_text(text), None, "{text}");
    }

    let time = Time::constant(10, 20, 30, 500_000_000);
    for text in ["10:20:30.5", "10:20:30.5Z", "10:20:30.500+02:00"] {
        assert_eq!(decode_time_from_text(text), Some(time), "{text}");
    }
    let minute = Some(Time::constant(10, 20, 0, 0));
    assert_eq!(decode_time_from_text("10:20"), minute);
    assert_eq!(decode_time_from_text("10"), None);
    assert_eq!(decode_time_from_text("noon"), None);
}

/// The end of year 9999, a common "never", reads as a `DateTime`; as a `Timestamp`, whose range
/// ends before it, it is an error.
#[test]
fn the_end_of_year_9999_is_past_a_timestamp() {
    driver_core::rt::test_block_on(async {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        let end = DateTime::constant(9999, 12, 31, 23, 59, 59, 0);
        let sql = "SELECT '9999-12-31 23:59:59', '9999-12-31T23:59:59+00:00', 253402300799";
        let row = query::<Sqlite>(sql).fetch_one(&mut conn).await.unwrap();
        for column in 0..3 {
            assert_eq!(row.get::<DateTime, _>(column), end);
            let error = row.try_get::<Timestamp, _>(column).unwrap_err().to_string();
            assert!(
                error.contains("outside the range of a `Timestamp`"),
                "{error}"
            );
        }
    });
}
