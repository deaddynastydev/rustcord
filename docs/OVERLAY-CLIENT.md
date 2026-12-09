# Overlay & Client — внутренние контракты (v0.1)

Этот документ фиксирует публичные API crates `rustcord-overlay` и `rustcord-client`,
чтобы сеть, UI и тесты писались против одного контракта. Wire-формат — `docs/PROTOCOL.md`.

---

## 1. `rustcord-overlay`

### 1.1. Конфигурация

```rust
pub struct OverlayConfig {
    pub secret: [u8; 32],              // секрет сети (из инвайта)
    pub bind: SocketAddr,              // 0.0.0.0:47811
    pub display_name: String,
    pub enable_multicast: bool,        // true по умолчанию
    pub bootstrap: Vec<SocketAddr>,    // адреса из инвайтов/настроек
    pub relay: Option<SocketAddr>,     // TCP-релей (этап 4)
}

pub struct Overlay {
    pub async fn start(
        cfg: OverlayConfig,
        identity: Arc<Identity>,
        events: mpsc::Sender<OverlayEvent>,
    ) -> Result<OverlayHandle, OverlayError>;
}
```

### 1.2. События (наружу)

```rust
pub enum OverlayEvent {
    Started { vip: VirtualIp, local_addr: SocketAddr },
    PeerUp { node: NodeId, vip: VirtualIp, endpoint: SocketAddr, display_name: String },
    PeerDown { node: NodeId, reason: DownReason },   // timeout | closed | error
    PeerUpdated { node: NodeId, rtt_ms: u32 },
    Frame { from: NodeId, frame: Frame },
    BlobChunk { from: NodeId, blob: BlobId, offset: u64, data: Vec<u8>, eof: bool },
    TransportChanged { via_relay: bool },
}
```

### 1.3. Управление

```rust
pub struct OverlayHandle { /* clone-able */ }

impl OverlayHandle {
    pub async fn send(&self, to: NodeId, frame: Frame) -> Result<(), OverlayError>;
    pub async fn broadcast(&self, frame: Frame) -> usize;      // число получателей
    pub fn peers(&self) -> Vec<PeerSnapshot>;                  // node, vip, rtt, via_relay, display_name
    pub fn vip(&self) -> VirtualIp;
    pub async fn connect_endpoint(&self, addr: SocketAddr) -> Result<(), OverlayError>;
    pub async fn shutdown(&self);
}

pub struct PeerSnapshot {
    pub node: NodeId, pub vip: VirtualIp, pub display_name: String,
    pub rtt_ms: Option<u32>, pub via_relay: bool, pub last_seen_ms: i64,
}
```

### 1.4. Поведение (обязательное)

- **Старт**: открыть UDP `bind` (`SO_REUSEADDR`), включить `SO_BROADCAST`/multicast loop,
  вступить в `239.144.7.11:47811` на всех интерфейсах (best-effort; ошибка не фатальна).
- **Discovery**: пока `< 2` пиров — раз в 3 с отправлять `HELLO` мультикастом и на `bootstrap`.
  На `HELLO` отвечать `HELLO_ACK` юникастом, инициировать Noise IK к отправителю (если ещё нет сессии).
- **Сессии**: одна `NoiseSession` на пира; состояние `Connecting → Handshaking → Up → Closed`.
  Роль инициатора — у узла с меньшим `NodeId` (детерминированно), чтобы не было двойных handshake.
- **Демультиплексор**: один reader-task читает сокет, парсит `OverlayHeader`, роутит в сессию
  по `src_vip`. Данные до `Up` — буферизуются (до 32 кадров на пира) или отбрасываются с логом.
- **Keepalive**: `PING` раз в 10 с; `PONG` обновляет RTT; нет трафика 45 с → `PeerDown(timeout)`.
- **Отправка**: кадр ≤ 64 КиБ; если `postcard` кадр + заголовок > 1200 — резать на
  `Frame::Chunk`-и не нужен: `Frame` передаётся как единый AEAD-пакет до 64 КиБ? НЕТ:
  UDP-пакет ограничен 1200, поэтому `send` режет зашифрованный payload на чанки и шлёт
  несколько UDP-пакетов с общим `msg_seq`; сборка на приёмнике.
  Проще и надёжнее для MVP: кадры ≤ 900 байт шлются одним пакетом; более крупные — через
  `BlobChunk`-механику (см. §1.5) с идентификатором сообщения.
- **VIP**: `VirtualIp::from_pubkey`; при коллизии с занятым — инкремент младшего байта,
  выбор детерминирован по сортировке NodeId (меньший узел сохраняет адрес).

### 1.5. Большие вложения (blob-транспорт)

```rust
pub async fn send_blob(&self, to: NodeId, blob: BlobId, bytes: &[u8]) -> Result<()>;
pub async fn broadcast_blob(&self, blob: BlobId, bytes: &[u8]) -> usize;
```
- `BlobOffer` → получатель отвечает `BlobRequest{offset:0,len}` → отправитель шлёт `BlobChunk`
  по 64 КиБ с паузой 1 мс → `eof` → получатель проверяет `blake3 == blob` и эмитит
  `OverlayEvent::BlobChunk{.., eof:true}`. При таймауте 10 с — повтор с последнего offset (3 попытки).
- Параллельно максимум 4 исходящих blob на пира; остальные в очереди.

### 1.6. Тесты (`crates/overlay/tests/`)

1. `two_nodes_exchange_frames`: два оверлея на 127.0.0.1:0, bootstrap друг друга,
   `PeerUp` в течение 3 с, `Ping`/`Pong` и произвольный `Frame` доходят.
2. `three_nodes_multicast`: три узла, discovery находит все три (если multicast в CI недоступен —
   тест помечается `#[ignore]`).
3. `blob_roundtrip`: 300 КиБ случайных данных, `send_blob`, проверка хэша и `eof`.
4. `peer_timeout`: узел B убит, у A через ≤ 50 с `PeerDown`.
5. `wrong_network_rejected`: другой `network_secret` — сессии нет, лог `network mismatch`.

---

## 2. `rustcord-client`

### 2.1. Модель MVP

- Одна «гильдия» на сеть (создаётся автоматически, имя = имя сети).
- Каналы: `general` (создаётся), пользователь может добавлять текстовые каналы;
  список синхронизируется через `GuildSync` при `PeerUp` и при изменении.
- Участники = все пиры оверлея; `presence` — из `Frame::Presence`.
- Личные сообщения: канал вида `dm:<peer_node>` (пока в UI — вкладка «Личные»).

### 2.2. API

```rust
pub struct Client { /* clone-able */ }

pub struct ClientConfig {
    pub data_dir: PathBuf,             // %APPDATA%/rustcord или ~/.local/share/rustcord
    pub display_name: String,
    pub secret: Option<[u8; 32]>,      // None → создать сеть и сгенерировать
    pub bootstrap: Vec<SocketAddr>,
    pub tenor_key: Option<String>,
}

impl Client {
    pub async fn start(cfg: ClientConfig, events: mpsc::Sender<ClientEvent>) -> Result<Client>;
    pub fn identity(&self) -> &Identity;
    pub fn invite(&self) -> String;                  // rustcord://...
    pub fn vip(&self) -> VirtualIp;
    pub async fn send_message(&self, channel: ChannelId, body: String, attachments: Vec<BlobId>) -> Result<Message>;
    pub async fn attach_bytes(&self, name: String, mime: String, bytes: Vec<u8>) -> Result<BlobMeta>;
    pub async fn send_typing(&self, channel: ChannelId);
    pub async fn edit_message(&self, channel: ChannelId, id: MessageId, body: String) -> Result<()>;
    pub async fn delete_message(&self, channel: ChannelId, id: MessageId) -> Result<()>;
    pub async fn history(&self, channel: ChannelId, before: Option<i64>, limit: usize) -> Result<Vec<Message>>;
    pub async fn search(&self, channel: ChannelId, q: &str) -> Result<Vec<Message>>;
    pub async fn channels(&self) -> Vec<ChannelInfo>;
    pub async fn create_channel(&self, name: String) -> Result<ChannelInfo>;
    pub async fn set_presence(&self, status: PresenceStatus);
    pub async fn peers(&self) -> Vec<PeerSnapshot>;
    pub fn blob_path(&self, id: &BlobId) -> Option<PathBuf>;
    pub async fn shutdown(&self);
}

pub enum ClientEvent {
    Ready { vip: VirtualIp, invite: String },
    PeerUp { peer: MemberInfo },
    PeerDown { node: NodeId },
    Message { message: Message, channel: ChannelId },
    MessageUpdated { message: Message, channel: ChannelId },
    MessageDeleted { id: MessageId, channel: ChannelId },
    Typing { node: NodeId, channel: ChannelId, until_ms: i64 },
    AttachmentReady { meta: BlobMeta, path: PathBuf },
    Error { context: String, message: String },
}
```

### 2.3. Правила

- Входящий `SendMessage`: сохранить в `store`, эмитить событие, отправить `MessageAck`.
- Свои сообщения: сохранить локально + `broadcast` (MVP: вся сеть; фильтрация по каналам — в UI).
- Вложения: `attach_bytes` → нормализация (media) → `blake3` → `store.insert_blob` →
  сохранить файл в `cache/blobs/<hex>` → `broadcast_blob` → вернуть `BlobMeta`.
- Приём blob: писать во временный файл, по `eof` — проверка хэша, переименование, событие.
- Автосоздание гильдии/канала при первом старте; id гильдии и `general` — детерминированные
  от `network_id` (`blake3(net_id || "guild")`), чтобы у всех узлов совпадали.
- Все ошибки — в `ClientEvent::Error`, никогда не паника.

### 2.4. Тесты

- `two_clients_chat`: два клиента в tempdir, инвайт, обмен сообщением, история и у обоих есть запись.
- `attachment_roundtrip`: 200 КиБ PNG, у второго появляется файл с тем же blake3.
- `reconnect_history`: перезапуск клиента, история сохранилась.
