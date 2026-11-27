use super::*;

#[test]
fn it_parses_username_with_at_sign_correctly() {
    let url = Url::parse("postgres://user@hostname:password@hostname:5432/database").unwrap();

    assert_eq!("user@hostname", decode_url_part(url.username()).unwrap());
}

#[test]
fn it_parses_password_with_non_ascii_chars_correctly() {
    let url = Url::parse("mysql://username:p@ssw0rd@hostname:5432/database").unwrap();

    assert_eq!(
        "p@ssw0rd",
        decode_url_part(url.password().unwrap()).unwrap()
    );
}

#[test]
fn url_login_reads_named_parts_and_leaves_out_the_rest() {
    let url = Url::parse("mysql://us%40er:p%40ss@host:3306/my%20db").unwrap();
    assert_eq!(
        url_login(&url).unwrap(),
        [
            Some("us@er".to_owned()),
            Some("p@ss".to_owned()),
            Some("my db".to_owned()),
        ]
    );

    let url = Url::parse("postgres://host:5432/").unwrap();
    assert_eq!(url_login(&url).unwrap(), [None, None, None]);
}
