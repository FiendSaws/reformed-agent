<p align="center">
  <picture>
    <source media="(max-width: 600px) and (prefers-color-scheme: light)" srcset=".github/assets/banner-phone-light.svg">
    <source media="(max-width: 600px)" srcset=".github/assets/banner-phone.svg">
    <source media="(prefers-color-scheme: light)" srcset=".github/assets/banner-light.svg">
    <img src=".github/assets/banner.svg" width="100%" alt="Reformed Agent. Una adaptación a Rust de Hermes Agent que funciona sin Python ni Node.js. Pixel art de un martillo golpeando un yunque junto al logotipo de Reformed Agent en letras de bloque con remates gruesos.">
  </picture>
</p>

<div align="center">

[![CI](https://github.com/yungSNAT/reformed-agent/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/yungSNAT/reformed-agent/actions/workflows/ci.yml?query=branch%3Amain) [![Codecov](https://codecov.io/gh/yungSNAT/reformed-agent/branch/main/graph/badge.svg)](https://app.codecov.io/gh/yungSNAT/reformed-agent/tree/main) [![Mutation score (cron notifications)](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FyungSNAT%2Freformed-agent%2Fmain%2F.github%2Fmutation-score%2Fbadge.json)](.github/mutation-score/report.md) [![Audit](https://github.com/yungSNAT/reformed-agent/actions/workflows/audit.yml/badge.svg?branch=main)](https://github.com/yungSNAT/reformed-agent/actions/workflows/audit.yml?query=branch%3Amain) [![SonarCloud](https://sonarcloud.io/api/project_badges/measure?project=yungSNAT_reformed-agent&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=yungSNAT_reformed-agent)<br> [![VirusTotal lookup](.github/assets/badges/virustotal.svg)](https://www.virustotal.com/gui/home/search)
[![rust: 1.100.1](.github/assets/badges/rust.svg)](docs/releases/v0.25.0.md#rust-11001) [![licence: MIT](.github/assets/badges/licence.svg)](#licencia)

[![CodeQL](https://github.com/yungSNAT/reformed-agent/actions/workflows/github-code-scanning/codeql/badge.svg?branch=main)](https://github.com/yungSNAT/reformed-agent/actions/workflows/github-code-scanning/codeql) [![OpenSSF Scorecard](https://img.shields.io/ossf-scorecard/github.com/yungSNAT/reformed-agent?label=Scorecard&labelColor=000000&style=flat)](https://scorecard.dev/viewer/?uri=github.com/yungSNAT/reformed-agent)

[English](README.md) | [简体中文](README.zh-CN.md) | [Español](README.es.md)

</div>

> Este documento es una traducción abreviada de [README.md](README.md); el README en inglés es la versión completa y actualizada.

## Qué es

Reformed Agent es un entorno de ejecución de agentes autónomos, con Rust como base, derivado de Hermes Agent, que se usa desde la línea de comandos o a través de plataformas de chat. Se instala como binarios de Rust y no necesita entorno de ejecución de Python ni de Node.js. Su objetivo es la paridad funcional con `NousResearch/hermes-agent` e incluye controles de fiabilidad, seguridad y supervisión por parte del operador. En cambio, el instalador desde código fuente del proyecto original añade Python 3.14, Node.js, npm, pnpm, ripgrep y FFmpeg; las herramientas que llaman a otro programa, como FFmpeg para video o `npx` para algunos servidores MCP, siguen necesitando ese programa.

## Por qué Rust

- **Un solo binario**: el bucle del agente, las herramientas, el gateway, las habilidades y la CLI/TUI están implementados de forma nativa en Rust, sin depender de Python ni de Node.js en tiempo de ejecución.
- **Pequeño y rápido al arrancar**: en la prueba comparativa del 12 de diciembre de 2026, en un equipo Linux x86_64, frente a Hermes Agent v1.0.2 la instalación ocupa 25,3 veces menos (43 504 416 B frente a 1 100 662 323 B) y `--version` en arranque en frío es 25,7 veces más rápido (60,111 ms frente a 1 544,649 ms). Son cifras de arranque y tamaño en un solo equipo, no una comparación general de velocidad. El método y las comparaciones con otras herramientas están en la sección [Footprint](README.md#footprint) del README en inglés.

Las tablas comparativas detalladas solo están en inglés: [Against Hermes Agent](README.md#against-hermes-agent) y [Against OpenClaw](README.md#against-openclaw). El estado actual del proyecto está en [Status](README.md#status).

## Instalación

### Binarios precompilados

Linux y macOS (`x86_64`, `aarch64`):

```bash
curl -fsSL https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.sh -o install.sh
bash install.sh
```

Windows (`x86_64`, PowerShell):

```powershell
irm https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.ps1 -OutFile install.ps1
.\install.ps1
```

Homebrew (macOS y Linux):

```bash
test -d "$(brew --repository local/reformed)/Formula" || brew tap-new --no-git local/reformed
curl -fsSL https://github.com/yungSNAT/reformed-agent/releases/latest/download/reformed-agent.rb -o "$(brew --repository local/reformed)/Formula/reformed-agent.rb" ||
  curl -fsSL https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/packaging/homebrew/reformed-agent.rb -o "$(brew --repository local/reformed)/Formula/reformed-agent.rb"
brew install local/reformed/reformed-agent
```

Debian, Ubuntu, Fedora y Rocky Linux (`x86_64`, `aarch64`): a partir de la primera versión posterior a v0.22.0, cada versión incluye también un `.deb` y un `.rpm` por arquitectura (v0.22.0 no los tiene). Instalan `reformed` en `/usr/bin`; instálalos con el gestor de paquetes del sistema (con privilegios de administrador):

```bash
dpkg -i reformed-agent-linux-x86_64.deb     # Debian, Ubuntu (installs or upgrades)
rpm -U reformed-agent-linux-x86_64.rpm      # Fedora, Rocky Linux, RHEL
```

Los paquetes `x86_64` contienen la compilación estática con musl, por lo que se instalan sobre cualquier glibc; los `aarch64` contienen la compilación con glibc y requieren glibc 2.39 o posterior. Antes de instalar, comprueba el archivo con `SHA256SUMS`. Para desinstalar, usa `dpkg --purge reformed-agent` o `rpm -e reformed-agent`. Los paquetes no ejecutan ningún script.

**Verificación y firmas.** Antes de desempaquetar, `install.sh` y [`scripts/install.ps1`](./scripts/install.ps1) comprueban el archivo con el `SHA256SUMS` de la versión y, si `cosign` está en el `PATH`, verifican también la firma de `SHA256SUMS`. Las versiones posteriores a v0.22.0 se firman con cosign 3: verifícalas con cosign 3.0 o posterior. Con `HERMES_REQUIRE_SIGNATURE=true` se rechaza cualquier instalación que no pueda verificarse así. `install.sh` rechaza un cosign anterior a 3.1.3 (2.6.5 en la serie 2), porque esas versiones pueden aceptar un paquete de firma falsificado.

Hasta la primera versión con los nombres nuevos, los instaladores y Homebrew instalan el binario de v0.22.0 con el nombre `reformed`; ese binario conserva el directorio de inicio de v0.22.0, `~/.hermes-agent-ultra`, y su pantalla de bienvenida.

**Actualización in situ.** En Linux o macOS, ejecuta `reformed update --apply`. Solo instala versiones de `yungSNAT/reformed-agent` firmadas por el flujo de publicación de ese repositorio, necesita cosign 3.1.3 o posterior (2.6.5 o posterior en la serie 2) en el `PATH` y conserva el binario anterior como `reformed.previous`. Rechaza versiones preliminares, versiones anteriores y cambios de versión mayor; tampoco actualiza instalaciones hechas con Homebrew, Nix, cargo o un gestor de paquetes del sistema, y no funciona en Windows; en esos casos usa los instaladores o el gestor de paquetes. `reformed update` por sí solo únicamente informa de si hay una versión nueva.

Cada archivo de versión incluye una atestación de procedencia de la compilación. El archivo de Linux de v0.22.0 se llama `hermes-linux-x86_64.tar.gz`; con los nombres nuevos será `reformed-agent-linux-x86_64.tar.gz`:

```bash
gh attestation verify hermes-linux-x86_64.tar.gz --repo yungSNAT/reformed-agent
```

### Imagen de contenedor

Las versiones posteriores a v0.23.1 publican también una imagen de Linux (`amd64`, `arm64`) basada en Debian 13, con `sh`, `bash` y `git`. `<version>` es la versión sin la `v`; `latest` apunta a la versión estable más alta. La imagen se ejecuta como el usuario 10000 y guarda el perfil en `/data`; para un montaje de enlace (bind mount), añade `--user "$(id -u):$(id -g)"`.

```bash
docker run --rm ghcr.io/yungsnat/reformed-agent:<version> --version
```

Para verificar la firma, la procedencia de la compilación y el SBOM de la imagen con cosign 3.1.3 o posterior y la CLI de GitHub, y ejecutarla por su digest, consulta [Container image](README.md#container-image).

### Aplicación de escritorio

Desde v0.23.0, descarga el instalador de escritorio desde [Releases](https://github.com/yungSNAT/reformed-agent/releases) y compruébalo con `SHA256SUMS`: el MSI para Windows x86_64, el DMG para Mac con Apple silicon o la AppImage para Linux x86_64. Si el instalador de Windows terminó pero v0.23.0 no se abrió, instala [v0.23.1](./docs/releases/v0.23.1.md) o posterior. En Linux, la AppImage necesita `libxkbcommon-x11` para abrir una ventana en X11; en Debian o Ubuntu, instala el paquete `libxkbcommon-x11-0` mediante `apt install libxkbcommon-x11-0` (con privilegios de administrador).

```bash
chmod +x reformed-desktop-linux-x86_64.AppImage
./reformed-desktop-linux-x86_64.AppImage
```

Para que un turno siga ejecutándose después de cerrar la ventana, consulta [Keep a turn running after closing the window](README.md#keep-a-turn-running-after-closing-the-window).

### Actualizar una instalación existente

Antes de instalar la distribución con el nombre nuevo, detén cualquier gateway en ejecución con el comando de tu instalación actual (en v0.22.0, `hermes-ultra gateway stop`; si tiene un servicio launchd de macOS, también `hermes-ultra gateway uninstall`). No supongas que es `hermes`: puede ser el comando del Hermes original, y detendría o desinstalaría el gateway de ese proyecto. El directorio de inicio predeterminado ahora es `~/.reformed-agent`; mientras no contenga ningún perfil y el anterior, `~/.hermes-agent-ultra`, sí lo tenga, todos los comandos siguen usando el directorio anterior, y nada se mueve, copia ni elimina. Para seguir usando tu perfil, define `HERMES_HOME`. Los pasos completos (incluidos los trabajos programados, las reglas de compresión y los trabajos de launchd) están en [Upgrading an existing install](README.md#upgrading-an-existing-install).

### Desde el código fuente

```bash
cargo install --git https://github.com/yungSNAT/reformed-agent hermes-cli --locked --bin reformed
```

Después de instalar, ejecuta `reformed setup`. El comando `hermes` del proyecto original puede coexistir con Reformed Agent.

### Desde una copia del repositorio

```bash
git clone https://github.com/yungSNAT/reformed-agent.git
cd reformed-agent
bash scripts/install.sh
```

El instalador busca primero un archivo precompilado que coincida; si no hay un archivo de versión para la plataforma de destino, compila desde el código fuente con `cargo` dentro de la copia. Elige otra ruta de instalación con `INSTALL_DIR=/usr/local/bin` y añade `--setup` para ejecutar el asistente de configuración al terminar.

## Primeros pasos

¿Buscas una ruta más corta? Consulta [README_QUICKSTART.md](./README_QUICKSTART.md).

Configuración:

```bash
reformed setup
```

Sesión interactiva:

```bash
reformed
```

De forma predeterminada, solo puede haber una sesión interactiva por directorio de inicio de Hermes, para evitar que varias sesiones de la TUI compartan el mismo estado por accidente. Si de verdad quieres sesiones en paralelo, ejecuta `HERMES_ALLOW_PARALLEL_INTERACTIVE=1 reformed`.

Consulta única:

```bash
reformed chat --query "summarize this repository"
```

`chat --query-file <path>` lee la instrucción de un archivo UTF-8 de 4 MiB como máximo, y `--query-file -` la lee de la entrada estándar. Una ejecución única puede limitarse solo para esa ejecución con `--max-turns <N>` y `--max-cost <USD>`, por ejemplo `reformed -z "fix the failing test" --max-turns 20 --max-cost 0.50`. Si uno de estos límites detiene la ejecución, el código de salida es 3. El límite de gasto es una estimación basada en el uso informado en cada respuesta y en el precio publicado del modelo, y se comprueba después de cada respuesta, así que el gasto puede superarlo como mucho en una respuesta. Las reglas completas y la tabla de códigos de salida están en la sección [Use](README.md#use) del README en inglés.

Modo gateway, en primer plano. Sin plataformas de chat, el gateway solo atiende trabajos cron y webhooks HTTP; `reformed gateway setup` habilita las plataformas:

```bash
reformed gateway run
```

Paquete de diagnóstico completo:

```bash
reformed doctor --deep --snapshot --bundle
```

### Migrar desde Hermes

```bash
reformed migrate                            # plan only: lists each item and writes nothing
reformed migrate --apply                    # migrate into a new home
reformed migrate --apply --into-existing    # add to a home that already exists
```

Migra `config.yaml`, `.env`, las sesiones de `state.db`, `memories/`, `skills/`, `SOUL.md`, `plugins/`, `cron/jobs.json` y `scripts/`. No migra `auth.json`: tendrás que volver a iniciar sesión en cada proveedor. No reemplaza nada que ya exista en el directorio de Reformed. Los trabajos cron se escriben en pausa, porque Reformed interpreta los horarios en UTC; revisa la hora de cada uno e inícialo con `reformed cron resume <id>`. Detalles en [Migrating from Hermes](README.md#migrating-from-hermes).

### Importar desde Claude Code o Codex

```bash
reformed import-agent claude-code            # plan only: lists each item and writes nothing
reformed import-agent claude-code --apply    # import
reformed import-agent codex --apply          # the same for Codex
```

Importa la memoria, los servidores MCP y las habilidades. Nunca lee las credenciales de ninguno de los dos agentes ni reemplaza nada existente. Las variables de entorno, cabeceras, entradas de memoria o habilidades que parecen contener secretos se omiten y se enumeran para que las añadas tú. Detalles en [Importing from Claude Code or Codex](README.md#importing-from-claude-code-or-codex).

## Funciones principales

- Núcleo nativo en Rust: bucle del agente, herramientas, gateway, habilidades y CLI/TUI basada en Ratatui.
- Enrutamiento de inferencia entre varios proveedores, con flujos de inicio de sesión OAuth.
- Backends locales y autoalojados de primera clase: Ollama, llama.cpp/llamafile, vLLM, MLX, endpoint de Apple ANE, SGLang, TGI, LM Studio, LMDeploy, LocalAI, KoboldCpp, text-generation-webui y TabbyAPI.
- 17 plataformas de chat integradas, además de servidor de API y webhooks.
- Backends de terminal: local, Docker, SSH y Singularity en todas las compilaciones. Modal y Daytona no se incluyen; si configuras uno, los comandos y las operaciones de archivos se detienen con un error en lugar de ejecutarse localmente.
- Trabajos cron, MCP, ACP, habilidades y subagentes.
- Memoria: memoria integrada y fusión de ContextLattice con proveedores de memoria externos.
- Motor de políticas en tiempo de ejecución, ramificación de sesiones con viaje en el tiempo y simulador de llamadas a herramientas.
- Herramientas de operación: instantáneas detalladas de `doctor`, trazas de reproducción y controles de sincronización y paridad con el proyecto original.
- Aplicación de escritorio desde v0.23.0.
- Sin generación de trayectorias por lotes ni entrenamiento por refuerzo: las herramientas `rl_*` y sus ejecutores por lotes se eliminaron porque informaban de ejecuciones simuladas y escribían texto fijo sin llamar a ningún modelo.

Los cambios concretos de este fork respecto al original están en [What Reformed changes](README.md#what-reformed-changes), y la lista completa de funciones en [Runtime features](README.md#runtime-features).

## Configuración

- El directorio de inicio predeterminado es `~/.reformed-agent`. Usa `HERMES_HOME` para elegir otro; si `HERMES_HOME` no está definido, también se acepta `REFORMED_AGENT_HOME`. El archivo de configuración principal es `config.yaml` y los secretos se guardan en el `.env` del directorio de inicio. Hay un ejemplo en [`cli-config.yaml.example`](./cli-config.yaml.example).
- El agente carga archivos de contexto del proyecto y de la persona: `SOUL.md`, `AGENTS.md`, `DESIGN.md`, `.hermes.md` / `HERMES.md`, `MEMORY.md` / `USER.md`.
- Los backends locales no necesitan clave de API y se pueden elegir en `reformed setup`; sus URL se pueden cambiar con variables de entorno como `OLLAMA_BASE_URL`. Consulta [docs/local-backends.md](./docs/local-backends.md).
- Memoria Mem0: ejecuta `reformed memory setup mem0 --mode selfhosted --host http://127.0.0.1:24220 -y`. Añade `--api-key ...` solo si el servidor autoalojado exige autenticación.
- Nous Portal: `reformed setup --portal` hace la configuración OAuth y `reformed portal info` muestra el estado actual. Puedes seguir usando tus propias claves para herramientas concretas. Consulta [Skip API-key collection With Nous Portal](README.md#skip-api-key-collection-with-nous-portal).
- MCP: con muchos servidores, define `mcp_tool_mode: gateway` en `config.yaml` y el modelo verá una sola herramienta `mcp` que busca y llama a las herramientas de los servidores. Consulta [docs/mcp.md](./docs/mcp.md).

## Seguridad

- Las habilidades se analizan antes de instalarse y antes de usarse. Modos de protección de habilidades: `strict` (predeterminado), `relaxed` (solo bloquea operaciones `rm` destructivas) y `off`.
- Modos de ejecución de herramientas controlados por políticas: `off`, `audit` (registra lo que bloquearía y deja ejecutar la llamada), `simulate` y `enforce`; preajustes: `strict`, `balanced`, `dev` y `relaxed`.
- Los valores predeterminados seguros se aplican en todos los puntos de entrada, incluida la CLI `reformed`: si `HERMES_SKILL_GUARD_MODE` y `HERMES_GUARD_MODE` no están definidas o están vacías, la protección de habilidades usa `strict`; si `HERMES_TOOL_POLICY_PRESET` y `HERMES_TOOL_POLICY_MODE` no están definidas o están vacías, la política de herramientas usa el preajuste `relaxed` en modo `enforce`. Define esas variables explícitamente para elegir `off`, `dev` o `audit`; la CLI conserva cualquier valor que configures.
- `security.tool_guard` puede indicar un programa que use el formato de hook PreToolUse de Claude Code; si está definido, los comandos de terminal locales, `write_file`, `patch` y los scripts cron lo consultan primero y solo se ejecutan si obtienen una autorización limpia.
- Los valores secretos cargados se detectan de forma exacta: los valores de variables de entorno cuyo nombre indica una credencial (como `*_API_KEY` o `*_TOKEN`) y los valores de claves de credenciales en `config.yaml` aparecen como `***` en la salida de las herramientas, y se rechaza toda llamada a herramienta cuyos argumentos contengan uno de ellos. No cuentan los valores de menos de 8 caracteres, las palabras cortas, las rutas, las referencias `${VAR}` ni los marcadores documentados; las copias codificadas o fragmentadas no se detectan.
- Los campos sensibles se ocultan en trazas y registros, y hay protecciones contra el recorrido de rutas (path traversal), las operaciones de archivo inseguras y las violaciones de límites en tiempo de ejecución.

Consulta [Security Posture](README.md#security-posture) y la [guía de seguridad](./website/docs/user-guide/security.md). Informa de vulnerabilidades por el canal privado que se indica en [SECURITY.md](./SECURITY.md), no en un issue público.

## Documentación

Las guías de este fork están en el repositorio; todavía no hay un sitio de documentación publicado. La guía de usuario de [`website/docs`](./website/docs) procede de Hermes Agent y de la adaptación original a Rust, y solo está actualizada en parte para este fork; si no coincide con el README, prevalece el README. Los documentos siguientes están en inglés.

- [README_QUICKSTART.md](./README_QUICKSTART.md): instalación, configuración y primera sesión.
- [Solución de problemas del instalador](./docs/installer-troubleshooting.md): `command not found` y otros problemas de instalación.
- [MCP](./docs/mcp.md): conectar servidores MCP y ofrecer las herramientas de Reformed por MCP.
- [Backends locales](./docs/local-backends.md): endpoints de modelos locales y autoalojados.
- [Ciclo de vida de las sesiones](./docs/session-lifecycle.md): dónde se guardan las sesiones y a quién pertenecen.
- [Seguridad](./website/docs/user-guide/security.md): aprobación de comandos, el tool guard y otros controles.
- [Informes de paridad](./docs/parity/README.md), [sincronización con el original](./docs/upstream-sync.md) y [registros de decisiones](./docs/decisions/README.md): cómo se mide la paridad, cómo se incorporan los cambios del original y las decisiones tomadas.
- [Cómo se ejecuta un turno](./docs/architecture/how-a-turn-runs.md): de la instrucción a la respuesta, con el archivo responsable de cada paso.
- [CONTRIBUTING.md](./CONTRIBUTING.md): entorno de desarrollo, reglas de PR y el control que prohíbe código incompleto (stubs).

## Contribuir

La CI local del repositorio es el control de referencia para el desarrollo y las versiones; GitHub Actions es solo una réplica alojada. Ejecútala en Linux (no se admite Windows):

```bash
CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target} cargo run --locked -q -p hermes-parity-tools -- run-repo-ci
```

Las pruebas de gobernanza de paridad usan pytest 9.2.0; si el Python de ese entorno no es `python3`, define `PARITY_PYTHON`. La cadena de herramientas de Rust está fijada en [`rust-toolchain.toml`](./rust-toolchain.toml). Empieza por [CONTRIBUTING.md](./CONTRIBUTING.md) para la configuración, lo que se espera de un PR, las reglas de paridad y el control de completitud. Las preguntas e ideas son bienvenidas en [Discussions](https://github.com/yungSNAT/reformed-agent/discussions).

## Licencia

Se distribuye bajo la licencia MIT. Consulta [LICENSE](./LICENSE), [NOTICE](./NOTICE) y [UPSTREAM_ATTRIBUTION.md](./UPSTREAM_ATTRIBUTION.md).

---

<p align="center"><sub>Post tenebras lux.<br>Hecho por <a href="https://github.com/yungSNAT">yungSNAT</a>. <i>Ad gloriam eius, non meam.</i></sub></p>
