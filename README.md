# Cup-string-Cup

Discord-подобный мессенджер на Rust с собственной виртуальной локальной сетью
(аналог Radmin VPN / VNT), E2E-шифрованием, вложениями, GIF-поиском и WebRTC в перспективе.
Кроссплатформенно: **Windows · Linux · Android**.

> Статус: ранний MVP. Ведётся активная разработка; API и wire-формат могут меняться.

## Что уже есть / что в работе

| Модуль | Состояние |
|---|---|
| `rustcord-proto` — wire-формат, модели, инвайты | готово |
| `rustcord-crypto` — Ed25519/X25519, Noise IK, AEAD, TOFU, safety numbers | готово |
| `rustcord-store` — встроенное хранилище (pure-Rust `redb`) | готово |
| `rustcord-overlay` — виртуальная LAN: IP, discovery, сессии, UDP | готово |
| `rustcord-media` — `Ctrl+V`, скриншоты, GIF (Tenor), вложения | готово |
| `rustcord-client` — сессии, гильдии, каналы, presence, вложения | готово |
| `rustcord-ui` / `rustcord-app` — интерфейс на egui, GIF-модалка, анимация | готово |
| `rustcord-relay` — self-hosted релей для NAT/офлайна | готово |
| `rustcord-vpn` — TUN (wintun / `/dev/net/tun`), нужны права администратора | готово (Windows/Linux) |
| `rustcord-voice` — голосовые комнаты, адаптивный битрейт 32–256 кбит/с | готово (beta) |
| Сети: до 100 профилей, создание/удаление/переименование/переключение | готово |
| Кастомизация по каждому блоку, 4 пресета, иконки Feather (MIT) | готово |
| Демонстрация экрана 720p (MJPEG, до 60 к/с) | готово (beta) |
| Кастомизация: светлая/тёмная тема, масштаб интерфейса | готово |
| `rustcord-webrtc` — str0m: host ICE, DTLS/SRTP, PCMU, SDP offer/answer | готово |
| WebRTC-звонки 1:1 (ICE/DTLS/SRTP) с fallback на оверлей | готово |
| WebRTC mesh для голосовых комнат, видео/экран как трек | следующий шаг |

## Почему так

- **Чистый Rust**: на целевой машине нет C-компилятора, поэтому никаких `ring`, `rusqlite`,
  `openssl` — только pure-Rust аналоги. Это заодно упрощает сборку под Android.
- **Своя виртуальная сеть**: узлы получают адреса `10.144.x.y` и видят друг друга как в LAN.
  Сначала — прикладной оверлей (чат, файлы), затем — настоящий TUN для игр и любых программ.
- **E2E по умолчанию**: Noise IK + ChaCha20-Poly1305; релей пересылает только шифротекст.
- **UI на egui**: один код на Windows/Linux, анимированные GIF, кастомная отрисовка чата.

Подробности: [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md), [`docs/PROTOCOL.md`](docs/PROTOCOL.md).

## Структура

```
crates/
  proto/    wire-формат и модели (без async, без UI)
  crypto/   идентичность, Noise, AEAD, trust store
  store/    redb-хранилище: сообщения, пиры, настройки, blobs
  overlay/  виртуальная LAN: адресация, discovery, UDP-сессии
  media/    буфер обмена, скриншоты, GIF, превью, передача файлов
  client/   бизнес-логика: гильдии, каналы, отправка, presence
  ui/       egui-виджеты и тема
  app/      бинарь приложения (desktop + android entry)
  relay/    self-hosted релей (бинарь)
  vpn/      TUN-бэкенды (feature-gated)
```

## Быстрый старт (после MVP)

```bash
cargo build --workspace
cargo test --workspace
cargo run -p rustcord-app
```

Создание сети: «Создать сеть» → появится инвайт-ссылка `rustcord://…` (её можно отправить
другому человеку или показать QR). Подключение: «Войти по инвайту» → вставить ссылку.

## Безопасность

- Ключи и пароли — `zeroize`; в БД и на диске — только шифротекст.
- TOFU-пиннинг ключей + safety numbers для ручной верификации.
- Релей не имеет ключей и не может прочитать трафик.
- Уязвимости: см. `SECURITY.md` (появится вместе с первым релизом).

## Лицензия

MIT OR Apache-2.0.
