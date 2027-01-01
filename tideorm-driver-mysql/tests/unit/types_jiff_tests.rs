use super::*;

#[test]
fn a_timestamp_column_reads_as_a_date_time_or_a_timestamp() {
    let stamp = [7, 0xEA, 0x07, 11, 14, 9, 30, 15];
    for ty in [ColumnType::Datetime, ColumnType::Timestamp] {
        let info = MySqlTypeInfo::binary(ty);
        assert!(<DateTime as Type<MySql>>::compatible(&info), "{ty:?}");
        assert!(<Timestamp as Type<MySql>>::compatible(&info), "{ty:?}");
        let value = MySqlValueRef {
            value: Some(&stamp),
            row: None,
            type_info: info,
            format: MySqlValueFormat::Binary,
        };
        let read: DateTime = Decode::<MySql>::decode(value.clone()).expect("decode failed");
        assert_eq!(read.to_string(), "2026-11-14T09:30:15");
        let read: Timestamp = Decode::<MySql>::decode(value).expect("decode failed");
        assert_eq!(read.to_string(), "2026-11-14T09:30:15Z");
    }
    let text = MySqlTypeInfo::binary(ColumnType::VarString);
    assert!(!<DateTime as Type<MySql>>::compatible(&text));
}

fn encoded(value: impl for<'q> Encode<'q, MySql>) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = value.encode_by_ref(&mut buf).expect("encode failed");
    buf
}

fn read<T: for<'r> Decode<'r, MySql>>(
    bytes: &[u8],
    ty: ColumnType,
    format: MySqlValueFormat,
) -> Result<T, BoxDynError> {
    T::decode(MySqlValueRef {
        value: Some(bytes),
        row: None,
        type_info: MySqlTypeInfo::binary(ty),
        format,
    })
}

#[test]
fn a_year_before_0_is_refused() {
    let mut buf = Vec::new();
    assert!(encode_date(&Date::constant(-1, 1, 1), &mut buf).is_err());
    encode_date(&Date::MAX, &mut buf).expect("9999-12-31 is a MySQL date");
    assert_eq!(buf, [0x0F, 0x27, 12, 31]);
}

/// The end of year 9999, a common "never", reads as a `DateTime`; as a `Timestamp`, whose range
/// ends before it, it is an error.
#[test]
fn the_end_of_year_9999_is_past_a_timestamp() {
    let end = DateTime::constant(9999, 12, 31, 23, 59, 59, 0);
    let bytes = encoded(end);
    for (bytes, format) in [
        (bytes.as_slice(), MySqlValueFormat::Binary),
        (b"9999-12-31 23:59:59".as_slice(), MySqlValueFormat::Text),
    ] {
        let column = ColumnType::Datetime;
        assert_eq!(read::<DateTime>(bytes, column, format).unwrap(), end);
        let error = read::<Timestamp>(bytes, column, format).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("outside the range of a `Timestamp`"),
            "{error}"
        );
    }
}

/// The length byte says which parts of a value follow it: a midnight or whole second leaves
/// the rest out, and the digits past a microsecond are cut.
#[test]
fn values_encode_in_the_shortest_form_and_read_back() {
    let date = Date::constant(2026, 11, 14);
    let day = [0xEA, 0x07, 11, 14];
    let cases: [(DateTime, &[u8], i32); 4] = [
        (date.at(0, 0, 0, 0), &[], 0),
        (date.at(9, 30, 15, 0), &[9, 30, 15], 0),
        (date.at(9, 30, 15, 1_500), &[9, 30, 15, 1, 0, 0, 0], 1_000),
        (
            date.at(23, 59, 59, 999_999_999),
            &[23, 59, 59, 0x3F, 0x42, 0x0F, 0],
            999_999_000,
        ),
    ];
    for (at, time, nanos) in cases {
        let expected = [&[u8::try_from(4 + time.len()).unwrap()], &day[..], time].concat();
        assert_eq!(encoded(at), expected, "{at}");
        let moment = Offset::UTC.to_timestamp(at).unwrap();
        assert_eq!(encoded(moment), expected, "{at}");

        let stored = at.with().subsec_nanosecond(nanos).build().unwrap();
        let back: Result<DateTime, _> =
            read(&expected, ColumnType::Datetime, MySqlValueFormat::Binary);
        assert_eq!(back.unwrap(), stored);
    }
}

#[test]
fn values_outside_a_date_or_time_are_errors() {
    for bytes in [
        [4, 0xEA, 0x07, 13, 1],
        [4, 0xEA, 0x07, 200, 1],
        [4, 0xEA, 0x07, 2, 30],
        // a year past `i16`, which is no year before 0
        [4, 0xFF, 0xFF, 1, 1],
    ] {
        let read = read::<Date>(&bytes, ColumnType::Date, MySqlValueFormat::Binary);
        assert!(read.is_err(), "{bytes:?}");
    }
    assert!(decode_time(3, &[200, 0, 0]).is_err());
    assert!(decode_time(7, &[1, 2, 3, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
}

#[test]
fn a_duration_keeps_its_sign_and_fraction() {
    for (text, nanos) in [
        ("-00:00:00.5", -500_000_000),
        ("-00:00:01.5", -1_500_000_000),
        ("00:00:01.5", 1_500_000_000),
        ("-838:59:59", -3_020_399_000_000_000),
        ("00:00:00", 0),
    ] {
        let duration: SignedDuration =
            read(text.as_bytes(), ColumnType::Time, MySqlValueFormat::Text).unwrap();
        assert_eq!(duration, SignedDuration::from_nanos(nanos), "{text}");
        let time = MySqlTime::try_from(duration).unwrap();
        assert_eq!(SignedDuration::from(time), duration, "{text}");
    }
    assert!(MySqlTime::try_from(SignedDuration::MIN).is_err());
}
