//! Two WebRTC sessions on loopback: ICE, DTLS, SRTP and PCMU audio.

#![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]

use std::f32::consts::PI;
use std::time::Duration;

use rustcord_webrtc::{WebRtcEvent, WebRtcSession};
use tokio::sync::mpsc;

fn pcm_frame(freq: f32) -> Vec<i16> {
    (0..320)
        .map(|index| {
            let value = (index as f32 * freq * 2.0 * PI / 16_000.0).sin();
            (value * 8_000.0) as i16
        })
        .collect()
}

async fn wait_connected(events: &mut mpsc::Receiver<WebRtcEvent>) {
    loop {
        match tokio::time::timeout(Duration::from_secs(10), events.recv()).await {
            Ok(Some(WebRtcEvent::Connected)) => return,
            Ok(Some(_)) => {}
            Ok(None) => panic!("event channel closed before connect"),
            Err(err) => panic!("WebRTC did not connect in 10 s: {err}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn webrtc_loopback_audio() {
    let bind: std::net::SocketAddr = "127.0.0.1:0".parse().expect("addr");
    let (mut dialer, offer) = WebRtcSession::caller(bind).await.expect("dialer");
    let mut answerer = WebRtcSession::callee(bind).await.expect("answerer");
    let answer = answerer.accept_offer(&offer).expect("answer");
    dialer.accept_answer(&answer).expect("accept answer");

    let (voice_out, voice_in) = mpsc::channel(128);
    let (_peer_voice_out, peer_voice_in) = mpsc::channel(128);
    let (dialer_events_out, mut dialer_events_in) = mpsc::channel(128);
    let (answerer_events_out, mut answerer_events_in) = mpsc::channel(128);

    let dialer_task = tokio::spawn(dialer.run(voice_in, dialer_events_out));
    let answerer_task = tokio::spawn(answerer.run(peer_voice_in, answerer_events_out));

    wait_connected(&mut dialer_events_in).await;
    wait_connected(&mut answerer_events_in).await;

    // ~1 s of 440 Hz PCM at 16 kHz, in 20 ms frames.
    for _ in 0..50 {
        voice_out
            .send(pcm_frame(440.0))
            .await
            .expect("send audio");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut received = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(WebRtcEvent::Audio(pcm))) =
            tokio::time::timeout(Duration::from_millis(500), answerer_events_in.recv()).await
        {
            received += pcm.len();
            if received > 1_000 {
                break;
            }
        }
    }
    assert!(received > 0, "no audio received over WebRTC");

    dialer_task.abort();
    answerer_task.abort();
}
