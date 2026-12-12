# Code signing Cup-string-Cup (для снятия SmartScreen/Defender)

SmartScreen и Defender блокируют **неподписанный** exe с новой репутацией.
Полностью решает проблему только подпись кода сертификатом OV/EV.

## 1. Подпись готового exe (если есть .pfx)

```powershell
powershell -File scripts\sign.ps1 -Pfx C:\path\cert.pfx -Password "пароль"
```

Скрипт находит `signtool.exe` в Windows SDK, подписывает SHA-256 и ставит
метку времени DigiCert. После подписи пересоберите архив и опубликуйте новый
релиз — SmartScreen доверяет подписи, а репутация набирается по хешу.

Для EV-сертификата (токен/HSM) используйте `signtool sign /sha1 <thumbprint>`
с хранилищем сертификатов.

## 2. Что уже сделано в 0.7.0

- В exe встроен `VERSIONINFO`: ProductName, FileDescription, FileVersion,
  ProductVersion, OriginalFilename.
- Встроен манифест: `asInvoker`, `Common-Controls 6.0`, DPI-aware,
  longPathAware, поддерживаемые ОС Windows 8.1/10/11.
- `UNBLOCK.cmd` снимает метку «скачано из интернета».
- `RUN-AS-ADMIN.cmd` запускает с правами администратора (для VPN/брандмауэра).
- SHA-256 архива публикуется в описании релиза.

Это снижает эвристические срабатывания, но не заменяет подпись.

## 3. Ложное срабатывание Defender

Отправьте файл в Microsoft (бесплатно, 1–3 дня):
<https://www.microsoft.com/en-us/wdsi/filesubmission>

Укажите:
- файл `cup-string-cup.exe` (или архив),
- «I believe this file is incorrectly detected»,
- в описании: open-source messenger Cup-string-Cup, Rust, подпись отсутствует,
  ссылка на GitHub-релиз.

После обновления сигнатур блокировка снимается у всех.

## 4. Что делать пользователю сейчас

1. Запустить `UNBLOCK.cmd` из архива (или Properties → Unblock у exe).
2. Если SmartScreen: «Подробнее» → «Выполнить в любом случае».
3. Если Defender: «Разрешить на устройстве» для `cup-string-cup.exe`.
4. Крайняя мера — исключение только для папки приложения в Защитнике;
   отключать защиту целиком не нужно и не рекомендуется.
