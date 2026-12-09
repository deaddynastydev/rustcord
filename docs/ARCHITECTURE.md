# Rustcord — Discord-подобный мессенджер на Rust с виртуальной локальной сетью

> Статус: черновик v1. Дата: 2026-12-09. Цель: кроссплатформенный (Windows / Linux / Android)
> мессенджер, работающий поверх собственной виртуальной локальной сети, с E2E-шифрованием,
> вложениями, GIF-поиском и (позже) WebRTC-голосом/видео.

---

## 1. Цели и границы

### 1.1 Что делаем
1. **Виртуальная локальная сеть (VLAN-аналог Radmin VPN / VNT)** — на Rust.
   Каждому узлу выдаётся виртуальный IP `10.144.x.y`; узлы видят друг друга как в одной LAN.
2. **Мессенджер Discord-типа** поверх этой сети: серверы (guilds) → каналы → сообщения,
   личные сообщения, список участников, история, поиск, unread.
3. **Вложения**: вставка картинки из буфера (`Ctrl+V`), кнопка `+`, drag&drop,
   скриншот «одной кнопкой», поиск и вставка GIF (Tenor/Giphy), превью и лайтбокс.
4. **Шифрование**: E2E между участниками (Noise IK + AEAD), TOFU-пиннинг ключей,
   «safety numbers» для верификации. Релей не видит открытый текст.
5. **WebRTC** (следующий этап): голос, видео, шаринг экрана — чистый Rust (`str0m`).

### 1.2 Чего в MVP нет (сознательно)
- Полноценный интернет-шлюз через VPN (NAT для произвольного трафика) — этап 5.
- Push-уведомления Android через FCM — этап 7.
- Групповые звонки (SFU) — после 1:1 WebRTC.

### 1.3 Ключевые продуктовые решения
| Вопрос | Решение | Почему |
|---|---|---|
| GUI | `egui` + `eframe` | Чистый Rust, быстрый прототип, анимированный GIF «из коробки» (`egui_extras`), работает на Win/Linux; Android — через `android-activity` |
| Транспорт | UDP + QUIC (`quinn`) | UDP — для оверлея и hole punching; QUIC — для релея и передачи файлов |
| Шифрование | `snow` (Noise IK/XX) + `chacha20poly1305` | Проверенная схема, без самодельной криптографии |
| Идентичность | Ed25519 (`ed25519-dalek`) | Компактные подписи, ключ = стабильный ID узла |
| Хранилище | SQLite (`rusqlite`, bundled) + FTS5 | Один файл, кроссплатформенно, поиск по истории |
| GIF | Tenor API v2 (+ Giphy fallback) | Официальные API, есть русская выдача, простой REST |
| Скриншоты | `xcap` | Win/Linux/macOS из коробки |
| Буфер обмена | `arboard` | Win/Linux(+wayland)/macOS, картинки и текст |
| TUN | `tun` (wintun / `/dev/net/tun`) | Зрелый crate; на Android — `VpnService` отдельным бэкендом |

---

## 2. Архитектура

```
┌────────────────────────────────────────────────────────────────────┐
│                        rustcord-app (eframe)                        │
│  Экраны: вход/инвайт · guilds+channels · чат · DMs · настройки      │
└───────────────┬───────────────────────────────┬────────────────────┘
                │                               │
        ┌───────▼────────┐              ┌───────▼────────┐
        │  rustcord-ui   │              │ rustcord-media │
        │ виджеты, тема, │              │ paste, screen, │
        │ composer, GIF  │              │ GIF, thumbs    │
        └───────┬────────┘              └───────┬────────┘
                │                               │
        ┌───────▼───────────────────────────────▼────────┐
        │              rustcord-client                   │
        │  сессии, гильдии/каналы, отправка, presence,   │
        │  вложения, уведомления, настройки              │
        └───────┬───────────────────────┬────────────────┘
                │                       │
   ┌────────────▼─────────┐   ┌─────────▼──────────┐
   │   rustcord-overlay   │   │  rustcord-store    │
   │ виртуальная LAN:     │   │ SQLite + FTS5      │
   │ IP, peers, discovery │   │ история, вложения  │
   │ UDP, hole punching   │   └────────────────────┘
   └───────┬──────┬───────┘
           │      │
  ┌────────▼──┐ ┌─▼──────────────┐   ┌────────────────┐
  │ rustcord- │ │ rustcord-crypto│   │ rustcord-proto │
  │ vpn (TUN) │ │ Noise, AEAD,   │   │ wire-форматы   │
  │ wintun/   │ │ TOFU, инвайты  │   │ postcard       │
  │ tun/      │ └────────────────┘   └────────────────┘
  │ VpnService│
  └───────────┘
                ▲
                │  (опционально, self-hosted)
        ┌───────┴───────────────────────────────┐
        │           rustcord-relay              │
        │ QUIC-релей: presence, mailbox (E2E),  │
        │ ретрансляция пакетов оверлея          │
        └───────────────────────────────────────┘
```

### 2.1 Слои и зависимости (строго вниз, без циклов)

```
proto   ← crypto ← overlay ← vpn
                    ↑
store ← client → media → ui → app
                    ↓
                  relay (отдельный бинарь, зависит только от proto+crypto)
```

- `proto` — **никаких** зависимостей на tokio/egui. Только `serde`, `postcard`, `uuid`, `time`.
- `crypto` — чистая, детерминированная, покрыта тестами и (позже) fuzz.
- `overlay` — `tokio`, сеть, без UI. Тестируется в одном процессе (N узлов на 127.0.0.1).
- `ui` — только отрисовка и ввод; вся логика в `client`.
- `app` — сборка проводки (wiring) и жизненный цикл.

---

## 3. Виртуальная локальная сеть (`overlay` + `vpn`)

### 3.1. Адресация
- Подсеть по умолчанию: `10.144.0.0/16` (настраивается).
- Виртуальный IP узла: `10.144.(h >> 8 & 0xff).(h & 0xff)` где `h = blake3(pubkey)[0..2]`,
  с разрешением коллизий (детерминированно по списку участников сети).
- `10.144.255.255` — broadcast сети, `10.144.0.1` — «сеть» (владелец инвайта).
- Идентификатор сети: `network_id = blake3(network_secret)[0..16]` — узлы одной сети
  видят друг друга, чужие пакеты отбрасываются.

### 3.2. Обнаружение узлов (discovery), по приоритету
1. **Прямой инвайт**: строка `rustcord://<network_id>@<ip>:<port>#<pubkey_b64>` или QR.
   Приглашённый сразу знает адрес и ключ — соединение без брокера.
2. **LAN-мультикаст**: `239.144.x.y:47811`, пакет `HELLO` c `network_id` — находит пиров
   в одной физической LAN (это и есть «аналог Radmin» в простейшем виде).
3. **Релей/брокер** (если настроен): presence + выдача внешних адресов пиров.
4. **Ручной список** в настройках.

### 3.3. Установка соединения
```
A                                   B
│ HELLO(net_id, pubA, nonceA) ─────►│
│◄──── HELLO_ACK(net_id, pubB, nonceB, virtual_ipB)
│ Noise IK handshake (initiator A)  │
│◄═══════ AEAD-сессия ═════════════►│
│ KEEPALIVE (10 s), RTT-измерение   │
```
- Handshake: `snow::Builder::new(params).build_responder/initiator` c статическим
  ключом Ed25519→X25519 (конверсия через `curve25519-dalek`) и эфемерными ключами.
- Сессионные ключи → отдельные для каждого направления (`k1`/`k2`), nonce-счётчик,
  защита от replay.
- Пакет оверлея: `[ver:1][net_id:16][src_vip:4][dst_vip:4][aead_len:2][ciphertext]`.
- MTU: 1200 байт полезной нагрузки; фрагментация на уровне оверлея (не IP).
- Пока TUN выключен: оверлей передаёт **прикладные кадры** (чат, файлы) — этого достаточно
  для мессенджера. С TUN — те же кадры несут сырые IP-пакеты.

### 3.4. NAT traversal и релей
- Прямое UDP-соединение, hole punching через известные адреса (STUN-подобный обмен
  на брокере + `SO_REUSEADDR`-сокеты).
- Если прямой путь недоступен 3 попытки / 5 с — переключение на релей:
  релей пересылает зашифрованные пакеты оверлея (он не может их расшифровать).
- Релей видит только `net_id`, `src/dst vip`, размер. Это сознательно.

### 3.5. TUN-бэкенд (этап 5)
- Windows: `wintun.dll` (скачивается/кладётся рядом с exe), адаптер «Rustcord».
- Linux: `/dev/net/tun`, `ip tuntap add`, адрес `10.144.x.y/16`, `ip link set up`.
- macOS: `utun` (позже).
- Android: `VpnService` + `Builder.addAddress/addRoute`, `ParcelFileDescriptor`.
- Пакетный цикл: `read(tun) → route(dst_vip) → encrypt → udp_send`;
  обратно: `udp_recv → decrypt → write(tun)`.
- **Важно**: для MVP TUN опционален (`--features tun`), т.к. требует прав администратора.

### 3.6. Точки отказа / ограничения
- Один UDP-порт на процесс (`47811`), не конфликтует с играми.
- При смене сети (Wi-Fi → LTE) — пересоздание сокета и повторный handshake.
- Симметричный NAT без релея — соединения нет; UI показывает статус «только релей».

---

## 4. Протокол и шифрование

### 4.1. Типы сообщений (`proto`)
```rust
enum ClientFrame {
    Hello { net: NetworkId, pubkey: PublicKey, nonce: [u8;16] },
    HelloAck { ... },
    Presence { status, activity: Option<String> },
    ChannelList { guild: GuildId },
    SendMessage { channel: ChannelId, msg: MessageBody, attachments: Vec<AttachmentRef> },
    Ack { up_to: MessageId },
    Typing { channel: ChannelId },
    BlobRequest { id: BlobId, offset: u64, len: u32 },
    BlobChunk { id: BlobId, offset: u64, data: Vec<u8> },
    CallSignal { kind, sdp_or_ice },   // этап 6
    Ping/Pong,
}
```
- Кодирование: `postcard` (компактно, без схемы, стабильно при `#[serde]`).
- Конверт: `magic "RC1" + version + kind + msg_id(uuid) + ts(i64) + payload`.
- Все прикладные сообщения подписываются Ed25519 отправителем; получатель проверяет
  подпись и `net_id` до обработки.

### 4.2. Криптография
| Слой | Примитив | Crate |
|---|---|---|
| Идентичность | Ed25519 | `ed25519-dalek` |
| Обмен ключами | X25519 | `x25519-dalek` |
| Транспорт | Noise IK (`Noise_IK_25519_ChaChaPoly_BLAKE2s`) | `snow` |
| Полезная нагрузка | ChaCha20-Poly1305 | `chacha20poly1305` |
| KDF | HKDF-SHA256 | `hkdf` |
| Хэш | BLAKE3 | `blake3` |
| Пароль хранилища | Argon2id | `argon2` |
| QR/инвайты | base32 + checksum | `data-encoding` |

- **Групповые сообщения**: sender keys (у каждого участника свой chain key,
  распространяется по парным Noise-сессиям), ratchet на сообщение. Полный Double Ratchet —
  после MVP (сейчас: sender key + forward secrecy на сессию).
- **At-rest**: файл БД шифруется ключом из Argon2id(пароль), вложения — ChaCha20-Poly1305.
- **TOFU**: первый ключ пинается; при смене — красное предупреждение + «safety number».

### 4.3. Модель доверия
- Нет центрального сервера доверия. Релей — «глупый» и недоверенный.
- Инвайт-ссылка содержит `network_secret` (256 бит) → кто имеет ссылку, тот в сети.
- Ротация секрета сети = новый инвайт (старые узлы остаются, новые — только по новому).

---

## 5. Медиа и вложения (`media`)

### 5.1. Вставка и отправка
| Триггер | Реализация |
|---|---|
| `Ctrl+V` | `arboard::Clipboard::get_image()` → PNG → превью в composer |
| Кнопка `+` | файловый диалог (`rfd`) + drag&drop (`egui` input) |
| Скриншот | `xcap::Monitor::capture_image()` → выбор области (свой crop-оверлей) → attach |
| GIF-кнопка | модалка поиска Tenor: запрос → сетка превью → клик → attach как «GIF» |
| Drag&drop | `egui::Context::input(|i| i.raw.dropped_files)` |

### 5.2. Пайплайн вложения
```
источник → bytes → sniff (infer) → normalize (image crate: max 4096px, webp/png/jpg)
        → thumbnail 256px → blake3 hash = BlobId → store (локально + раздача пирам)
        → AttachmentRef { id, name, mime, w, h, size, kind: Image|Gif|File }
```
- Передача: chunked по 64 КиБ поверх оверлея, с возобновлением (`BlobRequest.offset`).
- GIF: сохраняем оригинал + первый кадр для превью; в чате — анимация (`egui_extras::gif`),
  по клику — лайтбокс (zoom/pan, `Ctrl+scroll`).
- Лимит: 25 МБ на файл (настраивается), 10 МБ на картинку после нормализации.
- Кэш: `%APPDATA%/rustcord/cache/blobs/<blobid>` (Linux: `~/.local/share/rustcord`).

### 5.3. Tenor API
- Endpoint: `https://tenor.googleapis.com/v2/search?q=…&key=…&limit=24&media_filter=gif,tinygif`
- Ключ: в настройках или `RUSTCORD_TENOR_KEY`; без ключа — кнопка GIF скрыта с подсказкой.
- Кэш результатов 10 мин, превью грузятся лениво (egui image loader + `reqwest`).
- Attribution «Powered by Tenor» обязателен по ToS.

---

## 6. Хранилище (`store`)

```sql
guild(id, name, icon_blob, created_at)
channel(id, guild_id, name, kind, topic, position)
peer(id, pubkey, vip, display_name, avatar_blob, trusted, last_seen, safety_number)
message(id, channel_id, author_id, ts, body, edited_at, reply_to, deleted)
attachment(id, message_id, blob_id, name, mime, w, h, size, kind)
blob(id, size, mime, path, created_at)
read_state(channel_id, last_read_message_id)
setting(key, value)
message_fts USING fts5(body, content='message', content_rowid='rowid')
```
- WAL-режим, `busy_timeout`, миграции встроенные (`user_version`).
- Поиск: FTS5 + `bm25`, подсветка совпадений в UI.

---

## 7. UI (`ui` + `app`)

### 7.1. Раскладка (как в Discord, но проще)
```
┌──────┬──────────────────────┬──────────────────────────────┐
│ гильд│  каналы              │  чат                         │
│ 72px │  240px               │  заголовок + лента + composer│
│      │  # general           │  ┌─────────────────────────┐ │
│      │  # rust              │  │ сообщения (виртуализация)│ │
│      │  ▸ voice             │  └─────────────────────────┘ │
│      │                      │  [+] [GIF] [😀] [@] [📎]     │
│      │  участники (справа)  │  ┌─────────────────────────┐ │
└──────┴──────────────────────┴──│ ввод (multiline)        │ │
                                  └─────────────────────────┘ │
```
- Виртуализованная лента (рисуем только видимые сообщения + overscan).
- Группировка сообщений по автору/времени, hover-actions (react, reply, edit, delete).
- Composer: multiline, `Shift+Enter` — перенос, `Enter` — отправить, вставка картинок,
  превью вложений с крестиком, drag&drop-подсветка.
- Тёмная тема по умолчанию, акцентный цвет, масштабирование UI.
- Лайтбокс: клик по картинке → полноэкранный просмотр, `←/→` между вложениями, `Esc`.

### 7.2. Кроссплатформенность UI
- `app` содержит `main.rs` (desktop) и `android.rs` (точка входа `android-activity`).
- Все иконки — встроенные SVG/шрифт (без внешних файлов).
- Буфер обмена/скриншоты — за `cfg(target_os)`-адаптерами; на Android скриншот
  невозможен без прав → кнопка скрыта, вставка из буфера работает.

---

## 8. Релей (`relay`)

- Бинарь `rustcord-relay`, конфиг TOML: порт, лимиты, `network_secret` для закрытых сетей.
- QUIC (`quinn`) + `rustls` c self-signed сертификатом, пиннинг по отпечатку в инвайте.
- Функции: presence, mailbox (офлайн-сообщения в запечатанном виде, TTL 30 дней),
  ретрансляция оверлейных пакетов, выдача наблюдаемых адресов (STUN-lite).
- Не хранит ключи, не расшифровывает. Логи — только метаданные.
- Разворачивается `docker compose up` (Dockerfile + compose в репо).

---

## 9. WebRTC (этап 6)

- `str0m` (чистый Rust, sans-IO): 1:1 голос/видео/шаринг экрана.
- Сигналинг — через оверлей (`CallSignal` в `proto`), ICE — host + srflx через релей.
- Захват: `cpal` (аудио), `nokhwa`/`xdg-desktop-portal` (камера/экран).
- Кодеки: Opus (`audiopus`/`opus`), VP8/H264 (`openh264`), fallback — без видео.
- Android: `oboe` для аудио, `CameraX` — позже.

---

## 10. Безопасность

- Никакого `unsafe` в `proto`/`crypto` (`#![forbid(unsafe_code)]`).
- Секреты в памяти: `zeroize` для ключей, `secrecy` для паролей.
- Лимиты: размер кадра ≤ 64 КиБ, частота сообщений ≤ 10/с на пира, размер БД.
- Защита от:
  - replay — счётчик nonce + окно;
  - downgrade — версия в конверте, отказ при `ver < MIN`;
  - spoofing — подпись Ed25519 каждого прикладного кадра;
  - amplification — релей отвечает только после handshake.
- Аудит: `cargo audit` в CI, `cargo deny` для лицензий.

---

## 11. Структура репозитория

```
rustcord/
├── Cargo.toml                 # workspace, [workspace.dependencies]
├── rust-toolchain.toml
├── README.md
├── docs/
│   ├── ARCHITECTURE.md        # этот файл
│   ├── PROTOCOL.md            # wire-формат, байт-в-байт
│   ├── THREAT-MODEL.md
│   └── ROADMAP.md
├── crates/
│   ├── proto/                 # wire-типы, конверт, версии
│   ├── crypto/                # identity, noise, aead, tofu, invites
│   ├── overlay/               # виртуальная LAN, discovery, peers, udp
│   ├── vpn/                   # TUN: wintun/tun/vpnservice (feature-gated)
│   ├── store/                 # sqlite, миграции, fts
│   ├── media/                 # paste, screenshot, gif, blobs, thumbs
│   ├── client/                # сессии, гильдии, отправка, presence
│   ├── ui/                    # egui-виджеты, тема, лента, composer
│   ├── app/                   # eframe + android entry, wiring
│   └── relay/                 # сервер-релей (бинарь)
├── xtask/                     # сборка android, релизы, линт
├── assets/                    # иконки, шрифты (встроенные)
└── .github/workflows/ci.yml   # fmt, clippy, test, audit, build win/linux
```

---

## 12. Дорожная карта

| Этап | Содержание | Критерий готовности |
|---|---|---|
| **0** | Скелет workspace, CI, docs, лицензия | `cargo build/test/clippy` зелёные |
| **1** | `proto` + `crypto` + локальный чат по UDP в одной LAN | 2 процесса обмениваются текстом, история в SQLite |
| **2** | `overlay`: виртуальные IP, инвайты, discovery, Noise-сессии | 3 узла видят друг друга, статусы online/offline |
| **3** | `media`: `Ctrl+V`, `+`, скриншот, drag&drop, Tenor GIF, blob-передача | картинка и GIF ходят между узлами, лайтбокс |
| **4** | `relay` + mailbox + presence | чат работает через интернет за NAT |
| **5** | `vpn` TUN (Win/Linux) | `ping 10.144.x.y` между узлами, игры видят LAN |
| **6** | WebRTC 1:1 (голос/видео/экран) | звонок между двумя узлами |
| **7** | Android (cargo-apk, VpnService, буфер, камера) | APK ставится и обменивается сообщениями |

**MVP сегодняшнего дня = этапы 0–1 + каркас 2–3** (см. `docs/ROADMAP.md`).

---

## 13. Риски и решения

| Риск | Влияние | Митигация |
|---|---|---|
| TUN требует прав администратора | VPN не работает «из коробки» | оверлей без TUN для чата; TUN — опция |
| Симметричный NAT | нет P2P | релей с E2E (не читает трафик) |
| `egui` на Android сыроват | проблемы с IME/скроллом | абстракция UI, ранний прототип на телефоне |
| GIF-API лимиты/ключи | нет GIF | Giphy fallback + свой прокси-кэш |
| Размер exe (eframe+wintun) | ~15–25 МБ | `opt-level="z"`, `strip`, lto; приемлемо |
| Лицензии зависимостей | юридические | `cargo deny`, только Apache/MIT |

---

## 14. Инженерные соглашения

- Edition 2024, MSRV = текущий stable, `rustfmt` + `clippy -D warnings`.
- Ошибки: `thiserror` в библиотеках, `anyhow` в бинарях; никаких `unwrap` в прод-путях.
- Логи: `tracing` + `tracing-subscriber`, файл + stderr, уровни через `RUST_LOG`.
- Тесты: юнит в каждом crate, интеграционные — `crates/overlay/tests/` (N узлов на loopback),
  golden-тесты wire-формата в `proto`.
- Коммиты: Conventional Commits; CI на каждый PR; релизы — `cargo dist` (позже).

---

## 15. Открытые вопросы к владельцу продукта

1. Название/бренд (сейчас рабочее — **Rustcord**).
2. Нужен ли собственный сервер-релей в комплекте (self-hosted) или только P2P?
3. Ключ Tenor: свой или пользовательский в настройках? (сейчас — пользовательский).
4. Приоритет: сначала голос (WebRTC) или сначала настоящий VPN (TUN)?
