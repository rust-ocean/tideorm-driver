use super::*;

/// `localhost` may resolve to `::1` first, where nothing listens: the next address is tried.
#[test]
fn every_address_is_tried_and_nagle_is_off() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    crate::rt::test_block_on(async {
        let stream = tcp_stream("localhost", port).await.unwrap();
        assert!(stream.nodelay().unwrap());
    });
}
