use super::*;
use crate::test_support::packet;
use driver_core::net::ScriptedSocket;
use futures_util::FutureExt;

/// A greeting that names `mysql_clear_password` gets no password unless the options
/// enable the plugin, as a switch to it gets none.
#[test]
fn a_greeting_naming_cleartext_is_refused() {
    const GREETING: &[u8] = b"\n8.0.18\x00\x19\x00\x00\x00\x114aB0c\x06g\x00\xff\xff\xff\x02\x00\xff\xc7\x15\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00tL\x03s\x0f[4\rl4. \x00mysql_clear_password\x00";

    driver_core::rt::test_block_on(async {
        let options = MySqlConnectOptions::new()
            .password("secret")
            .ssl_mode(MySqlSslMode::Disabled);
        let socket = ScriptedSocket::new(packet(GREETING));
        let outcome = DoHandshake::new(&options)
            .do_handshake(socket)
            .now_or_never()
            .expect("the greeting is refused before any reply is awaited");
        let Err(error) = outcome else {
            panic!("the handshake went on");
        };
        assert!(error.to_string().contains("cleartext"), "{error}");
    });
}
