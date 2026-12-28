# Blackwire desktop en Rust (egui): estado del port

Port de `desktop/blackwire_desktop/` (PySide6, v2.1.1) y de `mcp_server/` a un
único binario. El backend (FastAPI + mitmproxy) no cambia: la app lo consume por
REST, WebSocket y SSE.

## Uso

```bash
cd desktop-rs
cargo run --release            # GUI
cargo test                     # nunca se conecta a un backend
cargo run -- --selftest        # prueba sin ventana, también aislada
cargo run -- --mcp             # servidor MCP por stdio
```

| Variable | Efecto |
|---|---|
| `BLACKWIRE_BASE_URL` | Backend (por defecto `http://127.0.0.1:5000`) |
| `BLACKWIRE_BACKEND_MODE` | `host`, `docker` o `auto` |
| `BLACKWIRE_BACKEND_DIR`, `BLACKWIRE_BACKEND_CMD`, `BLACKWIRE_PY` | Backend en modo `host` |
| `BLACKWIRE_CONFIG_DIR` | Carpeta de ajustes |
| `BLACKWIRE_TOKEN` | Token de la API; por defecto, el de `api-token` en la carpeta de ajustes |
| `BLACKWIRE_API_BIND` | Interfaz donde Docker publica la API (por defecto `127.0.0.1`) |
| `BLACKWIRE_EXTENSIONS_DIR` | Carpeta de extensiones, si la app no la encuentra (backend remoto) |
| `BLACKWIRE_START_TAB` | Página inicial (`history`, `repeater`, `sensitive`…) |

**Cuidado:** el backend se apaga solo 15 s después de irse su último cliente.
Para desarrollar, usa otro backend con `BLACKWIRE_BASE_URL`, no el de trabajo.

## Mapa del código

| Ruta | Contenido |
|---|---|
| `src/app/` | Shell: menús, paleta, diálogos, proxy, barra de estado |
| `src/tabs/` | Una página por herramienta |
| `src/runners/` | Intruder y Sensitive, fuera del hilo de la UI |
| `src/widgets/` | Visor HTTP, editor, diff, divisores, formularios |
| `src/api/`, `bridge.rs`, `realtime.rs` | REST, hilo tokio, WS y SSE |
| `src/runtime.rs` | Ciclo de vida del backend (Docker o host) |
| `src/mcp.rs`, `src/mcp/` | Servidor MCP |
| `i18n/` | Catálogos es/pt (el inglés es el idioma fuente) |

## Diferencias con la app en Python

- El idioma se aplica al momento, sin reiniciar.
- «Forward modified» envía solo lo editado: no altera bodies binarios o truncados.
- Sensitive se detiene en 200.000 resultados y lo avisa.
- Importar Burp solo se permite en el proyecto activo (ver abajo).
- Repeater abre al arrancar todas las pestañas guardadas del proyecto.
- Se conservan extras del port previo (p. ej. temas, extensiones en la barra).

## Pendiente

- Las tareas de Authorization no sobreviven a cerrar la app.
- Probar Webhook.site contra el servicio real.
- Probar los diálogos nativos de abrir/guardar y los imports muy grandes.
- La mayoría de páginas solo están en español, como en Python; se traducen la
  shell, Intercept y MCP.
- La paleta no ordena por relevancia, igual que en Python.
- Probar a mano los instaladores en macOS y Windows (CI solo los construye).

## Acceso a la API (v2.5.1)

- `backend/services/guard.py` exige `X-Blackwire-Token` si el backend tiene
  `BLACKWIRE_TOKEN`; sin él (p. ej. `make start`) rechaza lo que venga de una web.
- `src/token.rs` crea el token y lo pasa al contenedor o a uvicorn; el addon del proxy
  lo hereda. Los clientes Python de `desktop/` solo funcionan sin token.
- Las páginas de render/replay se abren con un ticket temporal y en `sandbox`.

## Envío, sesión y hallazgos (v2.6.0)

- Cabeceras: `{nombre: valor}`; si un nombre se repite, el valor es una lista
  (`backend/utils/headers.py`, `src/rawhttp.rs`).
- `services/rawhttp.py` envía los bytes tal cual, solo por HTTP/1.1. El envío normal
  conserva la ruta escrita (`/a/../b`).
- `services/relogin.py` ejecuta la macro de login una vez por caducidad, con 60 s de
  espera entre intentos. Solo actúa si el request usa alguna `{{variable}}`.
- `services/authz.py` compara la respuesta original con la de cada identidad. Es una
  heurística por parecido: «Revisar» necesita criterio humano.
- Los hallazgos guardan copias de los requests: borrar el historial no los afecta.
- La importación omite lo que pasa del tope de requests por colección, y lo avisa.

## Limitaciones del backend (afectan a las dos apps)

- «Drop all» no avisa a los demás clientes.
- Importar Burp ignora el proyecto de la URL y escribe en el activo.
- Importar JSON no refresca el scope en memoria: editarlo después lo pisa.
- Los nombres de proyecto no se validan (path traversal); este cliente los rechaza.
- `PUT /api/extensions/{name}` reemplaza toda la configuración, sin versión.
- No hay forma de consultar si la intercepción de respuestas está activa.
- Los GET a URLs que acaban en extensión estática (`.png`, `.svg`, `.css`…) no se
  guardan ni se interceptan (`FILTERED_EXTENSIONS`).
