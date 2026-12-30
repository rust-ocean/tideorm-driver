use super::*;
use crate::test_support::{read_body, send};
use driver_core::connection::Connection;
use driver_core::executor::Executor;
use std::io::Read;

/// A server for one session that asks for data on a `COPY .. FROM STDIN` and returns each
/// `CopyData` payload it received.
fn copy_server() -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "postgres://test@{}/test?sslmode=disable",
        listener.local_addr().unwrap()
    );
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_body(&mut stream).unwrap();
        send(&mut stream, b'R', &0_u32.to_be_bytes()).unwrap();
        send(&mut stream, b'Z', b"I").unwrap();
        let mut data = Vec::new();
        loop {
            let mut tag = [0];
            if stream.read_exact(&mut tag).is_err() {
                return data;
            }
            let body = read_body(&mut stream).unwrap();
            match tag[0] {
                b'Q' if body.starts_with(b"COPY") => {
                    send(&mut stream, b'G', &[0, 0, 0]).unwrap();
                    continue;
                }
                b'Q' => send(&mut stream, b'C', b"SELECT 1\0").unwrap(),
                b'd' => {
                    data.push(String::from_utf8(body).unwrap());
                    continue;
                }
                b'c' => send(&mut stream, b'C', b"COPY 2\0").unwrap(),
                b'f' => send(&mut stream, b'E', b"SERROR\0C57014\0Mcopy failed\0\0").unwrap(),
                b'X' => return data,
                other => panic!("unexpected message {:?}", other as char),
            }
            send(&mut stream, b'Z', b"I").unwrap();
        }
    });
    (url, server)
}

#[test]
fn two_sources_are_copied_one_after_the_other() {
    let (url, server) = copy_server();
    driver_core::rt::test_block_on(async {
        let mut connection = PgConnection::connect(&url).await.unwrap();
        let mut copy = connection.copy_in_raw("COPY t FROM STDIN").await.unwrap();
        copy.read_from(&b"first\n"[..])
            .await
            .unwrap()
            .read_from(&b"second\n"[..])
            .await
            .unwrap();
        assert_eq!(copy.finish().await.unwrap(), 2);
        connection.close().await.unwrap();
    });
    assert_eq!(server.join().unwrap(), ["first\n", "second\n"]);
}

#[test]
fn a_copy_from_stdin_run_as_a_statement_fails_and_the_connection_goes_on() {
    let (url, server) = copy_server();
    driver_core::rt::test_block_on(async {
        let mut connection = PgConnection::connect(&url).await.unwrap();
        let error = connection.execute("COPY t FROM STDIN").await.unwrap_err();
        assert!(matches!(error, Error::InvalidArgument(_)), "{error:?}");
        connection.execute("SELECT 1").await.unwrap();

        let error = connection
            .copy_out_raw("COPY t FROM STDIN")
            .await
            .map(drop)
            .unwrap_err();
        assert!(matches!(error, Error::InvalidArgument(_)), "{error:?}");
        connection.execute("SELECT 1").await.unwrap();
        connection.close().await.unwrap();
    });
    assert!(server.join().unwrap().is_empty());
}
