# Rustcord Wire Protocol v0.1 (draft)

Все числа — little-endian. Строки — UTF-8, длина `u32`. Массивы — `u32` длина + элементы.
Кодирование полезной нагрузки — `postcard` (serde). Всё, что ниже, — стабильный контракт
между crates `proto` и `crypto`/`overlay`.

## 1. Идентификаторы

```rust
pub struct NodeId([u8; 32]);      // Ed25519 public key
pub struct NetworkId([u8; 16]);   // blake3(network_secret)[0..16]
pub struct MessageId([u8; 16]);   // uuid v4 bytes
pub struct ChannelId([u8; 16]);
pub struct GuildId([u8; 16]);
pub struct BlobId([u8; 32]);      // blake3(content)
pub struct VirtualIp([u8; 4]);    // 10.144.x.y
```

## 2. UDP-пакет оверлея (внешний конверт, до расшифровки)

```
offset size  field
0      4     magic = b"RCV1"
4      1     packet_kind: 1=HELLO 2=HELLO_ACK 3=NOISE 4=DATA 5=PING 6=PONG
5      16    network_id
21     4     src_vip
25     4     dst_vip
29     2     body_len
31     ..    body
```
- HELLO body: `postcard(Hello { pubkey: [u8;32], nonce: [u8;16], virtual_ip_hint: [u8;4], proto_version: u16 })`
- HELLO_ACK body: `postcard(HelloAck { pubkey, nonce, virtual_ip, proto_version })`
- NOISE body: сырые байты Noise-сообщения (handshake), максимум 1024.
- DATA body (фрагмент одного кадра):
  ```
  msg_seq: u32 || frag_index: u16 || frag_count: u16 || nonce_counter: u64 || ciphertext
  ```
  `ciphertext` = ChaCha20-Poly1305(fragment, aad = 31-байтовый заголовок || network_id ||
  msg_seq || frag_index || frag_count), nonce — из `nonce_counter` сессии.
  Открытый текст собирается по `(peer, msg_seq)` и декодируется как `Frame` (§4).
- Один UDP-пакет ≤ 1200 байт (заголовок 31 + тело 32 + ciphertext ≤ 1137).
  `frag_count` ≤ 64 → максимальный кадр ≈ 72 КиБ. Сборка с таймаутом 5 с, частичные
  наборы отбрасываются (счётчик `dropped_incomplete` в статистике).
- PING/PONG body: `u64` эхо-значение.

## 3. Noise

`Noise_IK_25519_ChaChaPoly_BLAKE2s`, prologue = `b"rustcord-v1" || network_id`.
Статические ключи — X25519, полученные из Ed25519 (`curve25519-dalek`-конверсия, как в libsodium
`crypto_sign_ed25519_pk_to_curve25519`).

**IK — два сообщения** (это нормально для Noise IK, третьего нет):
```
initiator -> responder : msg1 = e, es, s, ss
initiator <- responder : msg2 = e, ee, se   (initiator завершает после чтения msg2)
```
Forward secrecy обеспечивается эфемерными ключами (ee/es/se): компрометация статических
ключей не раскрывает прошлые сессии. Транспортные ключи берутся из состояния handshake
(`snow` transport), по одному на направление.

Запись: `counter: u64` (LE) + AEAD-шифротекст; `counter` и AAD-поля входят в открытый
текст, чтобы их нельзя было подменить; окно скольжения 64 защищает от replay.
Размер записи ≤ 1200 байт; более крупные кадры режутся на фрагменты (§2).

## 4. Прикладные кадры (`Frame`)

```rust
#[derive(Serialize, Deserialize)]
pub enum Frame {
    Presence { status: PresenceStatus, activity: Option<String> },
    GuildSync { guild: GuildInfo, channels: Vec<ChannelInfo>, members: Vec<MemberInfo> },
    ChannelSync { channel: ChannelId, messages: Vec<Message> },
    SendMessage { channel: ChannelId, message: Message },
    MessageAck { channel: ChannelId, up_to: MessageId },
    Typing { channel: ChannelId, until_unix_ms: i64 },
    EditMessage { channel, message_id, body },
    DeleteMessage { channel, message_id },
    BlobRequest { blob: BlobId, offset: u64, len: u32 },
    BlobChunk { blob: BlobId, offset: u64, data: Vec<u8>, eof: bool },
    BlobOffer { blob: BlobId, meta: BlobMeta },
    CallSignal { session: [u8;16], payload: Vec<u8> },   // этап 6
    Ping { nonce: u64 },
    Pong { nonce: u64 },
}
```

## 5. Модели

```rust
pub struct Message {
    pub id: MessageId,
    pub channel: ChannelId,
    pub author: NodeId,
    pub ts_unix_ms: i64,
    pub body: String,
    pub attachments: Vec<BlobId>,
    pub reply_to: Option<MessageId>,
    pub edited_at: Option<i64>,
}

pub struct BlobMeta {
    pub id: BlobId, pub name: String, pub mime: String,
    pub size: u64, pub width: u32, pub height: u32,
    pub kind: BlobKind,          // Image | Gif | File
    pub duration_ms: Option<u32>,
}

pub enum PresenceStatus { Online, Idle, Dnd, Offline }
```

## 6. Инвайт

```
rustcord://<network_id_b32>@<host>:<port>#<owner_pubkey_b32>?s=<network_secret_b32>
```
- `network_id = blake3(secret)[0..16]`; владелец обязан совпасть с `owner_pubkey`.
- base32 без паддинга, lowercase. Контрольная сумма — первые 4 байта blake3 для опечаток.

## 7. Порты и лимиты

| Параметр | Значение |
|---|---|
| UDP оверлея | 47811 |
| TCP релея | 47812 |
| Мультикаст discovery | 239.144.7.11:47811 |
| Max UDP payload | 1200 |
| Max Frame | 64 KiB |
| Chunk blob | 64 KiB |
| Keepalive | 10 s |
| Session timeout | 45 s |

## 8. Версионирование

- `PROTO_VERSION: u16 = 1`; в HELLO передаётся, при несовпадении major — отказ с логом.
- Любое расширение `Frame` — только новый вариант enum (postcard терпит неизвестные
  варианты? нет — поэтому `Frame::Unknown` не нужен, но получатель при ошибке декодирования
  отвечает `Ping` и не рвёт сессию).
