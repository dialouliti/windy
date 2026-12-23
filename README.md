# windy

`windy` — консольный AI-агент на Rust для запуска без интерактивного интерфейса. Он принимает промпт через `-p`, обращается к OpenAI-совместимой модели и возвращает ответ в stdout.

Проект включает agent loop с инфраструктурой tool calls, управление бюджетом контекста, события жизненного цикла и опциональную аналитику производительности. Поддерживаются провайдеры `openai` и локальный `apfel`.

## Возможности

- Headless-запуск одной командой: `windy [OPTIONS] -p <TEXT>`.
- Потоковые OpenAI-совместимые запросы `/chat/completions`.
- Последовательный agent loop с обработкой tool calls.
- Настройка через CLI, переменные окружения и TOML.
- Автоматическое ограничение контекста и результатов инструментов.
- Таймауты выполнения инструментов с per-tool override и отмена через уничтожение future.
- Замеры запросов к модели и вызовов инструментов со сводкой по времени и ошибкам.

## Требования

- Rust с поддержкой edition 2024 и Cargo.
- Для `openai` — API-ключ OpenAI.
- Для `apfel` — запущенный локальный OpenAI-совместимый сервер на `127.0.0.1:11434/v1`.

## Сборка и установка

Собрать release-бинарник:

```bash
cargo build --release
```

Бинарник будет доступен по пути `target/release/windy`.

Для установки команды `windy` в Cargo-bin каталог:

```bash
cargo install --path .
```

Во всех примерах ниже вместо установленной команды `windy` можно использовать `cargo run --`.

## Быстрый запуск

### Локальный apfel

```bash
windy --provider apfel -p "Объясни, что делает этот проект"
```

### OpenAI

```bash
export OPENAI_API_KEY="ваш-ключ"
windy --provider openai --model gpt-4o-mini -p "Напиши короткое приветствие"
```

Опции указываются перед `-p`. Все аргументы после `-p` объединяются в один промпт:

```bash
windy --provider apfel -p "Это один" "общий промпт"
```

## Аналитика производительности

Флаг `--analytics` выводит в stderr длительность каждого запроса к модели и каждого вызова инструмента, общую длительность запуска и сводку по вызовам, ошибкам и времени:

```bash
windy --provider apfel --analytics -p "Ответь одним словом: готово"
```

Пример диагностики:

```text
[analytics] model iteration=1 duration_ms=1250.420 status=ok
[analytics] summary duration_ms=1250.610 status=ok model_calls=1 model_errors=0 model_total_ms=1250.420 tool_calls=0 tool_errors=0 tools_total_ms=0.000
```

Для зарегистрированных инструментов дополнительно выводятся отдельные записи `tool` и агрегаты `tool_summary` по имени инструмента. Ответ модели при этом остаётся в stdout, поэтому его можно перенаправлять в файл или другую команду отдельно от аналитики.

Режим также включается через окружение:

```bash
WINDY_ANALYTICS=true windy --provider apfel -p "Проверь аналитику"
```

## Конфигурация

Автоматически загружаются файлы:

1. `~/.config/windy/config.toml` или `$XDG_CONFIG_HOME/windy/config.toml`;
2. `.windy/config.toml` в текущем проекте — имеет более высокий приоритет.

Пример `.windy/config.toml`:

```toml
provider = "apfel"

[agent]
max_iterations = 8

[analytics]
enabled = true

[providers.apfel]
base_url = "http://127.0.0.1:11434/v1"
model = "apple-foundationmodel"
```

Явный файл конфигурации:

```bash
windy --config ./my-config.toml -p "Проверь конфигурацию"
```

Приоритет настроек: CLI → `WINDY_*` и legacy env → проектный TOML → пользовательский TOML → значения по умолчанию. `OPENAI_API_KEY` задаётся только через переменную окружения.

Полная схема конфигурации и описание поведения находятся в [`docs/mvp.md`](docs/mvp.md).

## Разработка

```bash
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Smoke-проверка локального model gateway:

```bash
cargo run --example gateway_smoke
```

## Коды выхода

- `0` — успешное выполнение, `--help` или `--version`;
- `1` — ошибка конфигурации, провайдера или выполнения;
- `2` — неверные аргументы командной строки.
