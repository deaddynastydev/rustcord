# Cup-string-Cup 0.7.0-alpha — SmartScreen и Defender

## Что сделано против блокировок

- **VERSIONINFO в exe**: ProductName `Cup-string-Cup`, FileDescription,
  FileVersion/ProductVersion `0.7.0`, OriginalFilename `cup-string-cup.exe`.
- **Манифест приложения**: `asInvoker`, Common-Controls 6.0, DPI-aware,
  longPathAware, поддерживаемые ОС Windows 8.1/10/11.
- В архив добавлены:
  - `UNBLOCK.cmd` — снимает метку «скачано из интернета» со всех файлов папки;
  - `RUN-AS-ADMIN.cmd` — запуск от администратора (нужен для VPN и правил
    брандмауэра).
- Опубликован `docs/SIGNING-ANTIVIRUS.md`:
  - как подписать exe сертификатом (`scripts/sign.ps1`, SHA-256 + timestamp);
  - как отправить ложное срабатывание в Microsoft;
  - что делать пользователю сейчас.
- SHA-256 архива указан в описании релиза.

## Честно о причине

SmartScreen и Defender реагируют на **отсутствие подписи** и нулевую репутацию
нового хеша, а не на поведение приложения. Встроенные версия/манифест и
«Unblock» снимают часть предупреждений, но гарантированно убирает их только
подпись кода сертификатом OV/EV. Скрипт подписи готов — нужен сертификат.

## Проверки

- `(Get-Item exe).VersionInfo` показывает ProductName и версию 0.7.0.
- В exe присутствует `requestedExecutionLevel` (манифест встроен).
- `cargo build/test/clippy` — зелёные.
