//! End-to-end loopback: caller sends a tone, the callee must receive audio.
//!
//! This exercises SDP exchange, ICE, DTLS, SRTP and PCMU both ways without any
//! real audio devices.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use rustcord_webrtc::{IceConfig, WebRtcEvent, WebRtcSession};
use tokio::sync::mpsc;

fn bind() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

fn tone() -> Vec<i16> {
    let mut phase = 0.0_f64;
    (0..320)
        .map(|_| {
            phase += std::f64::consts::TAU * 440.0 / 16_000.0;
            sample(phase)
        })
        .collect()
}

#[allow(clippy::cast_possible_truncation)]
fn sample(phase: f64) -> i16 {
    (phase.sin() * 6_000.0) as i16
}

#[tokio::test]
async fn tone_travels_over_webrtc() {
    let (mut offerer, offer) = WebRtcSession::caller(bind(), &IceConfig::default())
        .await
        .expect("caller");
    let mut answerer = WebRtcSession::callee(bind(), &IceConfig::default())
        .await
        .expect("callee");
    let answer = answerer.accept_offer(&offer).expect("offer");
    offerer.accept_answer(&answer).expect("answer");

    let (mic_tx, mic_rx) = mpsc::channel::<Vec<i16>>(32);
    let (_idle_tx, idle_rx) = mpsc::channel::<Vec<i16>>(32);
    let (offer_ev_tx, _offer_ev) = mpsc::channel(64);
    let (answer_ev_tx, mut answer_ev) = mpsc::channel(64);

    let offer_task = tokio::spawn(offerer.run(mic_rx, offer_ev_tx));
    let answer_task = tokio::spawn(answerer.run(idle_rx, answer_ev_tx));

    let feeder = tokio::spawn(async move {
        for _ in 0..150 {
            let _ = mic_tx.send(tone()).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    let mut connected = false;
    let mut frames = 0usize;
    let mut peak = 0i16;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    while tokio::time::Instant::now() < deadline {
        let received = tokio::time::timeout(Duration::from_millis(500), answer_ev.recv()).await;
        let Ok(Some(event)) = received else {
            continue;
        };
        match event {
            WebRtcEvent::Connected => connected = true,
            WebRtcEvent::Audio(pcm) => {
                frames += 1;
                for sample in &pcm {
                    peak = peak.max(i16::try_from(sample.unsigned_abs()).unwrap_or(i16::MAX));
                }
                if frames > 10 && peak > 100 {
                    break;
                }
            }
            WebRtcEvent::Disconnected => break,
        }
    }

    feeder.abort();
    offer_task.abort();
    answer_task.abort();

    assert!(connected, "ICE/DTLS never connected");
    assert!(frames > 0, "no RTP audio received");
    assert!(peak > 100, "received audio is silent (peak {peak})");
}
