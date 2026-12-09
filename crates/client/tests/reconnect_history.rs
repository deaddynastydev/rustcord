//! A client restart keeps its message history.

mod common;

use std::time::Duration;

use common::EVENT_CAPACITY;
use rustcord_client::Client;
use rustcord_crypto::random_network_secret;
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_history() {
    let secret = random_network_secret();
    let dir = tempfile::tempdir().expect("temp dir");
    let general = common::general_id(&secret);

    {
        let (tx, _rx) = mpsc::channel(EVENT_CAPACITY);
        let client = Client::start(common::config(dir.path(), "Alice", secret, Vec::new()), tx)
            .await
            .expect("client starts");
        for i in 0..3 {
            client
                .send_message(general, format!("msg {i}"), Vec::new())
                .await
                .expect("send message");
            // Distinct timestamps keep the store's (ts, id) ordering equal to
            // send order even with coarse clocks.
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        client.shutdown().await;
        // Dropping the last handle closes the store before the reopen.
        drop(client);
    }

    let (tx, _rx) = mpsc::channel(EVENT_CAPACITY);
    let reopened = Client::start(common::config(dir.path(), "Alice", secret, Vec::new()), tx)
        .await
        .expect("client reopens");
    let history = reopened.history(general, None, 100).await.expect("history");
    let bodies: Vec<String> = history.iter().map(|m| m.body.clone()).collect();
    assert_eq!(bodies, vec!["msg 0", "msg 1", "msg 2"]);

    reopened.shutdown().await;
}
