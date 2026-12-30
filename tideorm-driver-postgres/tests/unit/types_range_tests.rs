use super::*;
use crate::test_support::{binary, text};

fn read_text(value: &str) -> Result<PgRange<i32>, BoxDynError> {
    Decode::<Postgres>::decode(text(value, PgTypeInfo::INT4_RANGE))
}

#[test]
fn an_empty_range_is_an_error_not_the_unbounded_one() {
    let empty = binary(&[1], PgTypeInfo::INT4_RANGE);
    assert!(<PgRange<i32> as Decode<Postgres>>::decode(empty).is_err());
    let error = read_text("empty").unwrap_err();
    assert!(error.to_string().contains("empty range"), "{error}");
    assert_eq!(
        read_text("(,)").unwrap(),
        PgRange::from((Bound::Unbounded, Bound::Unbounded))
    );
}

#[test]
fn quoted_bounds_are_read_one_by_one() {
    assert_eq!(
        read_text(r#"["1","2")"#).unwrap(),
        PgRange::from((Bound::Included(1), Bound::Excluded(2)))
    );
    assert_eq!(
        read_text(r#"["1",)"#).unwrap(),
        PgRange::from((Bound::Included(1), Bound::Unbounded))
    );
    assert_eq!(
        read_text(r#"(,"2"]"#).unwrap(),
        PgRange::from((Bound::Unbounded, Bound::Included(2)))
    );
}
