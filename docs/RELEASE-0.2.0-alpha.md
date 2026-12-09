# Cup-string-Cup 0.2.0-alpha — WebRTC-ядро

Первый этап WebRTC: рабочий медиа-транспорт на `str0m`.

## Что сделано

- Новый крейт `rustcord-webrtc`:
  - **ICE** с host-кандидатами (для виртуальной LAN и локальных сетей);
  - **DTLS/SRTP** — шифрование медиа на уровне WebRTC;
  - **SDP offer/answer** строками (`to_sdp_string` / `from_sdp_string`);
  - **PCMU (G.711 µ-law)** поверх RTP: 8 кГц, 20 мс кадры;
  - API: `WebRtcSession::caller/callee`, `accept_offer/accept_answer`, `run`,
    события `Connected`/`Audio`/`Disconnected`.
- Криптопровайдер: `wincrypto` на Windows, `rust-crypto` на Linux — без OpenSSL и
  без C-сборки.
- Интеграционный тест `webrtc_loopback_audio`: два сеанса на loopback проходят
  ICE → DTLS → SRTP, после чего 440 Гц PCM реально доходит до второго сеанса
  (проверяется длина и поток аудио).

## Что пока нет

- **В приложении звонки всё ещё идут через оверлей** (PCMU/ADPCM/PCM + MJPEG).
  Ядро WebRTC готово, но UI-интеграция — отдельный шаг: передать SDP через
  `CallSignal`, поднять сеанс при Accept, переключить аудио на WebRTC и оставить
  оверлей как fallback, если ICE не сошёлся за 5 секунд.
- Видео/демонстрация экрана как WebRTC-трек — после аудио-интеграции.

## Проверки

`cargo build/test/clippy` — зелёные, включая новый WebRTC-тест.
