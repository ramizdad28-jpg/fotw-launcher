# Fallen of the Wild Launcher

Лаунчер игры Fallen of the Wild (Ramveric Studios): установка, докачка после обрыва,
обновление только изменённых файлов и запуск игры. Файлы раздаются из закрытого
бакета Cloudflare R2 только по личным ключам игроков.

В репозитории нет ни игры, ни секретов: ключ подписи, ключи R2 и ключи игроков
хранятся только у автора.

## Как устроено

- `core/` — общая логика: манифест, подпись Ed25519, план обновления, докачка по HTTP Range, проверка SHA-256.
- `launcher/` — окно лаунчера (Tauri 2). Открытый ключ подписи: `launcher/src-tauri/signing.pub`, адрес сервера: `server.txt`.
- `publish/` — `fotw-publish.exe`: выкладка сборки и выдача ключей игрокам.
- `worker/` — Cloudflare Worker: проверяет ключ игрока и отдаёт файлы из R2.
- Файлы в R2 лежат по хэшу (`objects/<sha256>`), поэтому неизменённые файлы не загружаются повторно,
  а версия переключается одной записью подписанного манифеста `channels/<канал>/manifest`.

## Выпуск версии игры

1. Один раз: `fotw-publish keygen` (создаёт `signing.key`, храни его в секрете и в резервной копии),
   открытый ключ вставить в `launcher/src-tauri/signing.pub`.
2. Один раз: заполнить `publish.toml` по образцу `publish.example.toml`.
3. Каждую версию:
   `fotw-publish upload "D:\Builds\Windows" --version 0.0.3 --exe FallenOfTheWild.exe --news "Что нового"`
4. После выпуска можно освободить место: `fotw-publish gc` удаляет файлы старых версий.
5. Игрокам: `fotw-publish add-key Имя` выдаёт ключ, `fotw-publish revoke-key Имя` отзывает.

## Сборка

`.exe` собирает GitHub Actions по тегу `v*` (или вручную), файлы появляются в Releases вместе с SHA256SUMS.txt.
