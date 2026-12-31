# windy

`windy` — консольный AI-агент на Rust для запуска без интерактивного интерфейса. Он принимает промпт через `-p`, обращается к OpenAI-совместимой модели и возвращает ответ в stdout.

Проект включает agent loop с инфраструктурой tool calls, управление бюджетом контекста, события жизненного цикла и опциональную аналитику производительности. Поддерживаются провайдеры `openai` и локальный `apfel`.

## Возможности

- Headless-запуск одной командой: `windy [OPTIONS] -p <TEXT>` или промпт из stdin.
- Финальный, потоковый текстовый и JSONL-вывод для автоматизации.
- Общий дедлайн агента и отмена по SIGINT/SIGTERM.
- Потоковые OpenAI-совместимые запросы `/chat/completions`.
- Последовательный agent loop с обработкой tool calls.
- Настройка через CLI, переменные окружения и TOML.
- Автоматическое ограничение контекста и результатов инструментов.
- Встроенные `read` / `edit` / `grep` / `bash` для работы с файлами, поиска и запуска разрешённых команд.
- Таймауты выполнения инструментов, потоковые лимиты вывода `bash` и завершение process group при отмене.
- Замеры запросов к модели и вызовов инструментов, суммарный token usage, startup и peak RSS со сводкой по времени и ошибкам.

## Требования

- Rust с поддержкой edition 2024 и Cargo.
- ripgrep (`rg`) в `PATH` для инструмента `grep`.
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

Промпт можно передать через stdin, опустив `-p` или указав `-p -`:

```bash
printf 'Объясни структуру проекта' | windy --provider apfel
windy --provider apfel -p - < prompt.txt
```

## Вывод и отмена

По умолчанию stdout содержит только финальный ответ, а диагностика и аналитика выводятся в stderr. Для потокового текста используйте `--stream`, для событий автоматизации — `--output-format jsonl`:

```bash
windy --provider apfel --stream -p "Расскажи о проекте"
windy --provider apfel --output-format jsonl -p "Прочитай README.md" > events.jsonl
```

Каждая JSONL-строка содержит одно событие `AgentEvent`, включая идентификаторы агента и сессии, порядковый номер, время и данные события. Режимы `--stream` и `--output-format jsonl` несовместимы.

Общий дедлайн по умолчанию составляет 600 секунд и настраивается через `--agent-timeout-secs`, `WINDY_AGENT_TIMEOUT_SECS` или `[agent] timeout_secs`. SIGINT и SIGTERM отменяют активный запрос или инструмент и возвращают коды 130 и 143 соответственно.

## Встроенные инструменты

CLI автоматически регистрирует четыре инструмента:

- `read` читает UTF-8 файл с номерами строк; поддерживает `offset` и `limit`;
- `edit` выполняет одну точную замену (`old_string` / `new_string`) или запись целиком (`content`) и возвращает unified diff;
- `grep` использует regex ripgrep, поддерживает `path`, `glob`, `ignore_case` и `max_results`;
- `bash` запускает разрешённую команду через `/bin/sh -c`, возвращает exit code, stdout и stderr.

Все пути файловых инструментов ограничены текущим рабочим каталогом, включая разрешение symlink. `read` и `edit` поддерживают файлы до 10 МиБ. Точечная замена требует ровно одного совпадения; запись выполняется атомарно с сохранением permissions существующего файла. Поиск учитывает стандартные ignore-правила ripgrep и завершает процесс `rg` при отмене или таймауте.

Для `bash` действует политика `deny` → `ask` → `allow` → `default_policy` с точным сравнением полной команды. По умолчанию `default_policy = "ask"`, поэтому в неинтерактивном режиме команда отклоняется без запуска. Разрешить отдельные команды можно через `tools.bash.allow`, а все команды для одного запуска — через `--bash-policy allow`. stdout ограничен 1 МиБ, stderr — 64 КиБ; таймаут, отмена и превышение вывода завершают всю process group.

Полный контракт аргументов и лимитов описан в [`docs/mvp.md`](docs/mvp.md).

## Аналитика производительности

Флаг `--analytics` выводит в stderr длительность каждого запроса к модели и каждого вызова инструмента, общую длительность запуска и сводку по вызовам, ошибкам и времени:

```bash
windy --provider apfel --analytics -p "Ответь одним словом: готово"
```

Пример диагностики:

```text
[analytics] model iteration=1 duration_ms=1250.420 status=ok
[analytics] summary duration_ms=1250.610 status=ok model_calls=1 model_errors=0 model_total_ms=1250.420 tool_calls=0 tool_errors=0 tools_total_ms=0.000
[analytics] usage responses=1 prompt_tokens=120 completion_tokens=8 total_tokens=128
[analytics] process startup_ms=4.820 peak_rss_bytes=28672000
```

Для зарегистрированных инструментов дополнительно выводятся отдельные записи `tool` и агрегаты `tool_summary` по имени инструмента. Строка `usage` суммирует токены ответов, для которых провайдер прислал usage. Строка `process` показывает время инициализации CLI до запуска agent loop и peak RSS процесса `windy` на macOS/Linux; эти метрики диагностические и не задают пороги приёмки. Ответ модели остаётся в stdout, поэтому его можно перенаправлять в файл или другую команду отдельно от аналитики.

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
timeout_secs = 600

[tools.bash]
default_policy = "ask"
allow = ["git status", "cargo test"]
ask = ["git push"]
deny = []
max_stdout_bytes = 1048576
max_stderr_bytes = 65536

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

Приоритет настроек: CLI → `WINDY_*` и legacy env → проектный TOML → пользовательский TOML → значения по умолчанию. Bash-списки в `WINDY_BASH_ALLOW` / `WINDY_BASH_ASK` / `WINDY_BASH_DENY` задаются JSON-массивами строк. `OPENAI_API_KEY` задаётся только через переменную окружения.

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
- `1` — ошибка конфигурации, провайдера, вывода или выполнения, включая общий дедлайн;
- `2` — неверные аргументы командной строки или отсутствующий/пустой промпт;
- `130` — отмена по SIGINT;
- `143` — отмена по SIGTERM.
