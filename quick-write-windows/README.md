# quick-write-windows

Dictado por voz y asistente rápido para escribir en **cualquier aplicación de Windows** (Antigravity, navegador, editores, Discord, Word, terminales, etc.).

Funciona con **Google Gemini API** (transcripción coherente, sin carga en tu PC + modo IA para resumir/redactar) y mantiene **Whisper local (`faster-whisper`)** como motor offline o fallback automático.

## Modos y gestos

- **`Shift derecho` (`mode = "dictate"`):** mantené apretado, hablá y soltá para transcribir limpiamente (con puntuación y sintaxis coherentes) y pegar en el cursor.
- **`Ctrl derecho` (`mode = "rewrite"`):** modo IA (con Gemini API) para dictar una orden o resumen — por ejemplo *"escribí un mail formal..."* o copiando un texto antes y diciendo *"resumime esto en 3 puntos"*.
- **Doble toque:** activa modo **manos libres** (tocá una vez para detener y pegar; límite de 115 s).
- **`Esc`:** cancela la grabación sin pegar nada.
- **Atajos normales intactos:** `Shift derecho` y `Ctrl derecho` siguen funcionando normal para mayúsculas o atajos gracias a `delay = 0.25`.
- **Píldora flotante sin robar foco:** muestra el nivel de micrófono y el modo activo (rojo para dictado, violeta para modo IA) sin quitarle el foco a tu ventana.
- **Terminales opcionales:** por defecto bloquea el pegado directo en terminales y ofrece tarjeta con botón **Copiar**. Con `dictate_in_terminals = true` pega directo usando `Ctrl + Shift + V`.
- **Portapapeles:** guarda el texto previo de tu portapapeles y lo restaura automáticamente a los 1.5 segundos.
- **Amigable con auriculares Bluetooth:** solo abre el micrófono mientras estás dictando.

## Instalación y uso bajo demanda

Requiere **Windows 10/11** y **Python 3.11**. Desde PowerShell dentro de `quick-write-windows`:

```powershell
.\install.ps1
```

Para usarlo cuando quieras (y sin dejar nada consumiendo recursos cuando no lo usás):
- Abrí `start.bat` (lo cerrás con `Ctrl + C`, la `X` de la consola o bandeja > **Salir**).
- *(Opcional)* `start_hidden.vbs` lo abre sin consola hasta que elijas **Salir** en la bandeja.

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

## Tests

```powershell
.\.venv\Scripts\python.exe -m pytest -v
```
