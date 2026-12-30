use super::*;

#[test]
fn test_options_formatting() {
    let options = PgConnectOptions::new().options([("geqo", "off")]);
    assert_eq!(options.options, Some("-c geqo=off".to_string()));
    let options = options.options([("search_path", "tideorm")]);
    assert_eq!(
        options.options,
        Some("-c geqo=off -c search_path=tideorm".to_string())
    );
    let options = PgConnectOptions::new().options([("geqo", "off"), ("statement_timeout", "5min")]);
    assert_eq!(
        options.options,
        Some("-c geqo=off -c statement_timeout=5min".to_string())
    );
    // https://www.postgresql.org/docs/current/libpq-connect.html#LIBPQ-CONNECT-OPTIONS
    let options =
        PgConnectOptions::new().options([("application_name", r"/back\slash/ and\ spaces")]);
    assert_eq!(
        options.options,
        Some(r"-c application_name=/back\\slash/\ and\\\ spaces".to_string())
    );
    let options = PgConnectOptions::new();
    assert_eq!(options.options, None);
}

#[test]
fn test_pg_write_escaped() {
    let mut buf = String::new();
    let mut x = PgOptionsWriteEscaped(&mut buf);
    x.write_str("x").unwrap();
    x.write_str("").unwrap();
    x.write_char('\\').unwrap();
    x.write_str("y \\").unwrap();
    x.write_char(' ').unwrap();
    x.write_char('z').unwrap();
    assert_eq!(buf, r"x\\y\ \\\ z");
}

#[test]
fn debug_leaves_the_password_and_client_key_out() {
    let options = PgConnectOptions::new_without_pgpass()
        .password("s3cret-pw")
        .ssl_client_key_from_pem("PRIVATE-KEY-BYTES");
    let shown = format!("{options:?}");
    assert!(shown.contains("password: Some(\"<redacted>\")"), "{shown}");
    assert!(!shown.contains("s3cret-pw"), "{shown}");
    assert!(!shown.contains("80, 82, 73"), "the key's bytes: {shown}");
}

#[test]
fn an_unreadable_environment_setting_fails_until_it_is_set() {
    let (mode, error) = env_setting::<PgSslMode>(
        "PGSSLMODE",
        Some("verify_full".into()),
        "disable or verify-full",
    );
    assert!(mode.is_none());
    let message = error.clone().unwrap();
    assert!(
        message.contains("PGSSLMODE") && message.contains("verify-full"),
        "{message}"
    );
    let (_, unset) = env_setting::<u16>("PGPORT", Some(String::new()), "a port");
    assert!(unset.is_none());

    let mut options = PgConnectOptions::new_without_pgpass();
    options.ssl_mode_error = error;
    options.port_error = Some("invalid PGPORT".into());
    assert!(options.check_environment().is_err());
    let options = options.port(5432);
    assert!(options.check_environment().is_err());
    let options = options.ssl_mode(PgSslMode::Require);
    assert!(options.check_environment().is_ok());
}
