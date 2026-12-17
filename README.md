# evil-http-server

[English](README.en.md)

Навмисно «злий» HTTP/1.1-сервер для тестів клієнтів завантаження. Поводиться
так, як реальні сервери у свій найгірший день:

| Шлях | Пастка |
|------|--------|
| `/plain/<size>` | чесний еталон: `Range`, `206`, `416`, `If-Range` |
| `/norange/<size>` | ігнорує `Range`, завжди `200` і все тіло |
| `/cut/<size>/<at>` | обіцяє `<size>`, закриває після `<at>` байтів — щоразу |
| `/flaky/<size>/<n>` | `503` + `Retry-After` на перші `<n>` запитів |
| `/changing/<size>` | новий `ETag` на кожен запит, застарілий `If-Range` → `200` |
| `/liar-length/<size>/<claimed>` | `Content-Length` бреше в обидва боки |
| `/gzip/<size>` | `Content-Encoding: gzip`, довжина стисненого тіла |
| `/slow/<size>/<bps>`, `/slow-range/<size>/<bps>` | дросель (другий — з чесним `Range`, щоб перевірити докачування) |
| `/redirect/<n>/<size>` | ланцюг із `n` редиректів |
| `/auth/<size>` | `403` без cookie і `Referer` |
| `/disposition/<case>` | підступний `Content-Disposition`: `CON.txt`, кінцева крапка, `..\..\evil.exe`, кирилиця, 300 символів, `filename*`, биті відсоткові послідовності, … |
| `/head-only/<size>`, `/no-head/<size>` | проба через `HEAD` і `405` на `HEAD` |

Кожне тіло — детермінований псевдовипадковий потік, заданий лише розміром,
тож `expected_sha256("/cut/10m/1000")` каже хеш того, що має опинитись на
диску, без жодних файлів-еталонів. Опційні фікстури HLS/DASH (master/media
плейлисти, живе ковзне вікно, `EXT-X-BYTERANGE`, AES-128, маркери FairPlay і
Widevine) — за фічею `streaming-fixtures`.

## Навіщо

[`wiremock`](https://crates.io/crates/wiremock) і
[`httpmock`](https://crates.io/crates/httpmock) — правильні інструменти для
моків API: матчери запитів, очікування, заготовлені відповіді. Вони віддають
відповіді через hyper, а він тримає протокол коректним, тож змусити їх
закрити сокет посеред тіла чи надіслати `Content-Length`, що не збігається
з тілом, непросто. Цей крейт — навпаки: без матчерів і налаштувань, фіксоване
меню збоїв на рівні протоколу, записаних у голий сокет, і цілить у код
менеджера завантажень (повтори, докачування, перевірка, імена файлів). Для
API беріть одне з них, для завантажувача — цей; разом вони уживаються.

- стартує на `127.0.0.1:0` (паралельні тести — без проблем),
  `base_url()`/`url()`, зупиняється в `Drop`;
- async (`EvilServer::start`, поточний рантайм Tokio) або blocking
  (`EvilServer::start_blocking`, власний потік: для `ureq`, blocking
  `reqwest`, `curl`);
- помилки на боці сервера зберігаються: `take_connection_errors()` дає тесту
  перевірити, що сервер не бачив битих запитів;
- одне з'єднання на запит (`Connection: close`), один діапазон на запит,
  фіксовані `Date`/`Last-Modified` — свідомі спрощення.

## Встановлення

```toml
[dev-dependencies]
evil-http-server = "0.1"
# з фікстурами HLS/DASH:
# evil-http-server = { version = "0.1", features = ["streaming-fixtures"] }
```

## Приклад

```rust
use evil_http_server::{EvilServer, expected_sha256, sha256_hex};
use std::io::{Read, Write};

let server = EvilServer::start_blocking()?;

// Тут має бути ваш клієнт завантаження; сирий сокет — щоб приклад був коротким.
let mut tcp = std::net::TcpStream::connect(server.addr())?;
tcp.write_all(b"GET /cut/8k/1000 HTTP/1.1\r\nHost: x\r\n\r\n")?;
let mut raw = Vec::new();
tcp.read_to_end(&mut raw)?;
let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("no head")? + 4;

// Сервер обіцяв 8 КіБ і зупинився після 1000 байтів.
assert_eq!(raw.len() - head_end, 1000);
// Після правильного докачування файл на диску має мати такий хеш:
let want = expected_sha256("/cut/8k/1000")?;
assert_ne!(sha256_hex(&raw[head_end..]), want);
# Ok::<(), Box<dyn std::error::Error>>(())
```

MSRV: Rust 1.88.

## Ліцензія

На ваш вибір: [Apache License, Version 2.0](LICENSE-APACHE) або
[MIT](LICENSE-MIT).

Якщо ви явно не вказали іншого, будь-який внесок, свідомо надісланий для
включення в цей крейт, у значенні ліцензії Apache-2.0, ліцензується подвійно,
як зазначено вище, без додаткових умов.

---

Винесено з [Downloader](https://github.com/RiasJ1Dar/downloader)
(Extracted from https://github.com/RiasJ1Dar/downloader).
