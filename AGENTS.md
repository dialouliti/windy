# AGENTS.md

## О проекте

`windy` — консольный (headless CLI) агент на Rust. Точка входа — команда `windy`, которая принимает промпт через `-p <текст>` или stdin и запускает агентский цикл без интерактивного TUI.

## Текущее состояние

- Cargo-пакет `windy`, edition 2024. Зависимости: `tokio`, `reqwest` (rustls), `serde`/`serde_json`, `thiserror`, `clap`, `toml`, `futures-util`, `uuid`, `tiktoken-rs`, `similar`, `libc`. Для тестов используется `tempfile`; инструмент `grep` запускает внешний `rg`.
- `src/main.rs` — тонкая точка входа: делегирует в `cli::run()`.
- `src/cli/` — разбор аргументов через `clap`, загрузка TOML/env/CLI-конфигурации (`src/cli/config.rs`), запуск tokio-runtime (current_thread) и агентского цикла. Промпт принимается через `-p` или stdin; аргументы после `-p` склеиваются в одну строку, опции указываются перед `-p`. Поддерживаются финальный текст, `--stream` и `--output-format jsonl`; диагностика выводится в stderr. Коды выхода: `0` — успех, `1` — ошибка конфигурации/выполнения или дедлайн, `2` — неверные CLI-аргументы/ввод, `130`/`143` — SIGINT/SIGTERM.
- Конфигурация: `.windy/config.toml` проекта переопределяет `~/.config/windy/config.toml` (или `$XDG_CONFIG_HOME/windy/config.toml`), затем применяются env и CLI. Явный `--config` заменяет автоматические файлы. Полная схема и приоритеты описаны в `docs/mvp.md`. `OPENAI_API_KEY` поддерживается только через env.
- `src/core/agent.rs` — agent loop с tool calls: `Agent<P: Provider>` держит историю (`src/core/context.rs`, `History`), получает SSE-поток модели, последовательно выполняет вызванные инструменты, добавляет результаты в контекст и повторяет запрос до финального текстового ответа. Лимит итераций передаётся в `Agent::new()`, по умолчанию 8. Общий дедлайн по умолчанию 600 секунд; дедлайн и SIGINT/SIGTERM отменяют активный future через общий путь завершения. Ошибки unknown tool / invalid JSON / выполнения возвращаются модели как результат tool call, без retry. `Agent` собирает `AnalyticsReport` с длительностью запуска, каждого model request и каждого tool call.
- `src/core/analytics.rs` — записи длительностей и статусов model/tool operations, суммарный usage ответов модели, общая сводка запуска и агрегаты по именам инструментов: вызовы, ошибки, суммарное / среднее / максимальное время. Отчёт доступен и при ошибке агента.
- `src/cli/analytics.rs` — опциональный вывод аналитики в stderr после завершения. Включается через `--analytics`, `WINDY_ANALYTICS=true` или `[analytics] enabled = true`; по умолчанию выключена. Выводит длительности model/tool operations, агрегаты по инструментам, суммарный token usage, время инициализации CLI и peak RSS процесса; startup/RSS диагностические, без порогов.
- `src/core/context.rs` — контекст-менеджер: полная история и request-view с бюджетом токенов. Для известных OpenAI-моделей используется `tiktoken-rs`, для apfel и неизвестных моделей — Unicode-эвристика. Учитываются системный промпт, схемы инструментов и резерв ответа; большие `ToolResult.content` урезаются с маркером, старые сообщения удаляются без разрыва assistant/tool-групп. Настройки `context.max_tokens`, `context.reserved_output_tokens`, `context.max_tool_result_tokens` имеют provider presets и переопределяются через TOML/env/CLI.
- `src/core/events.rs` — `EventBus` на bounded `tokio::sync::broadcast`, serde-события с `agent_id` / `session_id`, `sequence` и `timestamp_ms`. Переполнение не блокирует агента и сообщается подписчику через `Lagged`; CLI выводит события в режимах `--stream` и `--output-format jsonl`, а потерю событий считает ошибкой вывода. Размер очереди настраивается (`events.buffer_size`, `WINDY_EVENT_BUFFER_SIZE`, `--event-buffer-size`), по умолчанию 256.
- `src/core/gateway/` — model gateway: трейт `Provider` с `chat_stream()` и собирающим `chat()`, OpenAI-совместимый SSE-провайдер (`OpenAiProvider`, формат `/chat/completions`), схемы инструментов и сообщения `assistant.tool_calls` / `role=tool`. Gateway получает готовый `OpenAiConfig` и не читает env; HTTP-таймаут по умолчанию 120 секунд. Провайдеры `openai` и `apfel` выбираются в CLI. Smoke-проверка apfel: `cargo run --example gateway_smoke`.
- `src/tools/` — Tool runtime: асинхронный трейт `Tool`, `ToolRegistry`, `ToolContext` с рабочим каталогом, JSON-схемы параметров и структурированный `ToolResult`. Выполнение ограничено общим таймаутом 30 секунд (инструмент может переопределить) и байтовым лимитом результата 1 МиБ; обе настройки доступны через TOML/env/CLI. Таймаут возвращается модели как ошибка инструмента, отмена выполняется уничтожением future. CLI регистрирует `read` / `edit` / `grep` / `bash`: пути файловых инструментов ограничены каноническим `cwd`, файлы UTF-8 до 10 МиБ, edit поддерживает уникальную точечную замену и полную запись с атомарным rename и unified diff, grep использует внешний `rg` с `kill_on_drop`. Bash запускает `/bin/sh -c` в `cwd` с наследуемым env; exact-правила `deny` → `ask` → `allow` → `default_policy` настраиваются через `[tools.bash]`, env и CLI, по умолчанию `ask` отклоняет команду без spawn. Stdout/stderr ограничены отдельно (1 МиБ / 64 КиБ), таймаут, drop и переполнение вывода завершают Unix process group через `SIGKILL`.

## Структура проекта

Структура модулей в `src/`:

```text
src/
├── main.rs    # точка входа бинарника windy
├── core/      # agent loop, event bus, контекст-менеджер, gateway/
├── tools/     # Tool runtime, read/edit/bash/grep + edit-стратегии
└── cli/       # headless binary (мгновенный старт)
```

Назначение модулей и направление зависимостей (`cli` → `core` → `tools`):

- `cli/` — разбор аргументов, быстрый headless-запуск, вывод событий агента в stdout/stderr. Не содержит логики цикла и инструментов.
- `core/` — agent loop (запрос к модели → вызов инструментов → повтор до завершения), event bus для событий и стриминга, контекст-менеджер (история диалога, системный промпт, бюджет токенов).
- `tools/` — runtime (`Tool`, реестр, схемы и результаты), встроенные `read` / `edit` / `grep` / `bash`, атомарные edit-стратегии и политика разрешений команд.

## Команды

```bash
cargo build                      # сборка
cargo run -- -p "текст промпта"  # запуск CLI
cargo test                       # тесты
cargo clippy --all-targets       # линтер
cargo fmt                        # форматирование
```

## Live-проверки через OpenRouter

Если в окружении доступен `OPENAI_API_KEY` с ключом OpenRouter, помимо mock-тестов проверяй CLI на реальном OpenAI-совместимом провайдере. Для таких проверок используй `openai/gpt-4o-mini`: модель дешевле, а точность итогового ответа не важна — проверяются transport, streaming, tool calls и коды выхода. Ключ не выводить и не записывать в конфигурацию или репозиторий.

```bash
# Базовый запрос и streaming
cargo run -- --provider openai \
  --base-url "https://openrouter.ai/api/v1" \
  --model "openai/gpt-4o-mini" \
  --stream -p "Ответь одним словом: готово"

# Реальный tool call и follow-up по его результату
cargo run -- --provider openai \
  --base-url "https://openrouter.ai/api/v1" \
  --model "openai/gpt-4o-mini" \
  --stream -p "Используй read для README.md и кратко опиши проект"
```

## Соглашения

- Новые модули добавлять в соответствующую директорию `core/`, `tools/` или `cli/`, подключая через `mod.rs`.
- Точку входа `src/main.rs` держать тонкой: только делегирование в `cli`.

## Канбан-доска

- Доска проекта: `/Users/pavelananev/Documents/Obsidian Vault/windy-kanban.md`.
- При вопросах о задачах, статусах и планах проекта сначала прочитай доску.
- Для просмотра и изменения доски используй skill `obsidian-kanban`.
- После завершения задачи, представленной на доске, перенеси её в «Готово» и отметь выполненной.
