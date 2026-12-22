# quick-write-windows (Rust)

Dictado por voz y asistente rápido nativo para **cualquier aplicación de Windows** (Antigravity, navegador, editores, Discord, Word, terminales, etc.), compilado en un ejecutable nativo sin consola ni Python.

Funciona con **Google Gemini API** (transcripción coherente, sin carga en tu PC + modo IA para resumir/redactar) y mantiene **Whisper local (`whisper-rs` / `whisper.cpp` + Silero VAD GGML)** como motor offline o fallback automático.

## Modos y gestos

- **`Shift derecho` (`mode = "dictate"`):** mantené apretado, hablá y soltá para transcribir limpiamente (con puntuación y sintaxis coherentes) y pegar en el cursor.
- **`Ctrl derecho` (`mode = "rewrite"`):** modo IA (con Gemini API) para dictar una orden o resumen — por ejemplo *"escribí un mail formal..."* o copiando un texto antes y diciendo *"resumime esto en 3 puntos"*.
- **Doble toque:** activa modo **manos libres** (tocá una vez para detener y pegar; límite de 115 s).
- **`Esc`:** cancela la grabación sin pegar nada.
- **Atajos normales intactos:** `Shift derecho` y `Ctrl derecho` siguen funcionando normal para mayúsculas o atajos gracias a `delay = 0.25`.
- **Píldora flotante nativa sin robar foco:** renderizada por Win32 `UpdateLayeredWindow` (`tiny-skia` + transparencia alfa real) mostrando el nivel de micrófono y el modo activo (rojo para dictado, violeta para modo IA).
- **Terminales opcionales:** por defecto bloquea el pegado directo en terminales y ofrece tarjeta con botón **Copiar**. Con `dictate_in_terminals = true` pega directo usando `Ctrl + Shift + V`.
- **Portapapeles:** guarda el texto previo de tu portapapeles y lo restaura automáticamente a los 1.5 segundos.
- **Amigable con auriculares Bluetooth:** solo abre el micrófono (`cpal` / WASAPI) mientras estás dictando.

## Compilación e instalación

Requiere **Windows 10/11**, **Rust (`cargo`)**, **CMake**, **Clang/LLVM (`LIBCLANG_PATH`)** y toolchain C/C++ (MSVC Build Tools o WinLibs MinGW). Desde PowerShell dentro de `quick-write-windows`:

```powershell
.\install.ps1
```

Esto compila `quick-write-windows.exe` en modo `--release` (sin ventana de consola) y crea `config.toml` si no existe.

Para usarlo cuando quieras:
- Abrí `quick-write-windows.exe` o `start.bat` (lo cerrás desde la bandeja > **Salir**).
- Para depurar códigos de teclas en consola: `.\quick-write-windows.exe --test-keys`.

## Menú en la bandeja del sistema

Hacé clic derecho en el icono del micrófono:
- **Pausar / Reanudar dictado**
- **Motor:** `Automático (Gemini si hay key)`, `Gemini API`, `Whisper local`
- **Idioma:** `Español`, `English`, `Português`, `Automático`
- **Abrir / Recargar `config.toml`**
- **Abrir log**, **Salir**

## Configuración (`config.toml`)

```toml
[backend]
provider = "auto"            # usa Gemini si hay API key; si no, Whisper local
fallback_to_whisper = true   # si falla internet en dictado, cae a Whisper local

[gemini]
api_key = "TU_GEMINI_API_KEY"
model = "gemini-helium"
fallback_models = ["gemini-3.5-flash-lite", "gemini-3.1-flash-lite"]
thinking_level = "minimal"
```

Los modelos GGML de Whisper (`ggml-*.bin`) y Silero VAD (`ggml-silero-v5.1.2.bin`) se descargan automáticamente bajo demanda en `%LOCALAPPDATA%\quick-write\models\`.

## Tests

Desde la raíz del repositorio:

```powershell
cargo test --workspace
```
