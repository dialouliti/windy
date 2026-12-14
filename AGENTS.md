# AGENTS.md

## О проекте

`windy` — консольный (headless CLI) агент на Rust. Точка входа — команда `windy` с флагом `-p <текст>`, которая принимает промпт и запускает агентский цикл без интерактивного TUI.

## Текущее состояние

- Cargo-пакет `windy`, edition 2024. Зависимости: `tokio`, `reqwest` (rustls), `serde`/`serde_json`, `thiserror`.
- `src/main.rs` — тонкая точка входа: делегирует в `cli::run()`.
- `src/cli/` — разбор `-p <текст>` (аргументы после `-p` склеиваются в одну строку), запуск tokio-runtime (current_thread) и агентского цикла; ответ модели печатается в stdout. Без флага выводит usage и возвращает код `2`, при ошибках — код `1`.
- `src/core/agent.rs` — минимальный agent loop без инструментов: `Agent<P: Provider>` держит историю (`src/core/context.rs`, `History`: системный промпт + сообщения), вызывает модель и завершается после первого текстового ответа (лимит — `MAX_ITERATIONS` = 8).
- `src/core/gateway/` — model gateway: трейт `Provider`, OpenAI-совместимый провайдер (`OpenAiProvider`, формат `/chat/completions`). Конфиги: `OpenAiConfig::from_env()` (`OPENAI_API_KEY` обязательная, опциональные `OPENAI_BASE_URL`/`OPENAI_MODEL`) и `OpenAiConfig::apfel()` (локальный сервер `http://127.0.0.1:11434/v1`, модель `apple-foundationmodel`, без ключа; переопределяется `APFEL_BASE_URL`/`APFEL_MODEL`). Выбор провайдера — `provider_from_env()` по `WINDY_PROVIDER` (`openai` | `apfel`, дефолт `openai`). Smoke-проверка: `WINDY_PROVIDER=apfel cargo run --example gateway_smoke`.

## Структура проекта

Целевая структура модулей в `src/` (`tools/` пока предстоит создать):

```text
src/
├── main.rs    # точка входа бинарника windy
├── core/      # agent loop, event bus, контекст-менеджер, gateway/
├── tools/     # read/edit/bash/grep + edit-стратегии
└── cli/       # headless binary (мгновенный старт)
```

Назначение модулей и направление зависимостей (`cli` → `core` → `tools`):

- `cli/` — разбор аргументов, быстрый headless-запуск, вывод событий агента в stdout/stderr. Не содержит логики цикла и инструментов.
- `core/` — agent loop (запрос к модели → вызов инструментов → повтор до завершения), event bus для событий и стриминга, контекст-менеджер (история диалога, системный промпт, бюджет токенов).
- `tools/` — инструменты `read` / `edit` / `bash` / `grep`, стратегии редактирования файлов (точечная замена, запись целиком и т.д.).

## Команды

```bash
cargo build                      # сборка
cargo run -- -p "текст промпта"  # запуск CLI
cargo test                       # тесты
cargo clippy --all-targets       # линтер
cargo fmt                        # форматирование
```

## Соглашения

- Новые модули добавлять в соответствующую директорию `core/`, `tools/` или `cli/`, подключая через `mod.rs`.
- Точку входа `src/main.rs` держать тонкой: только делегирование в `cli`.
