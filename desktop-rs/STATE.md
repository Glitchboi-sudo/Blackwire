# Blackwire desktop en Rust (egui): estado del port

Port de `desktop/blackwire_desktop/` (PySide6, v2.1.0) y de `mcp_server/` a un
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
| `src/mcp.rs` | Servidor MCP |
| `i18n/` | Catálogos es/pt (el inglés es el idioma fuente) |

## Diferencias con la app en Python

- El idioma se aplica al momento, sin reiniciar.
- «Forward modified» envía solo lo editado: no altera bodies binarios o truncados.
- Sensitive se detiene en 200.000 resultados y lo avisa.
- Importar Burp solo se permite en el proyecto activo (ver abajo).
- Repeater abre al arrancar todas las pestañas guardadas del proyecto.
- Se conservan extras del port previo (p. ej. temas, extensiones en la barra).

## Pendiente

- Ejecutar `.github/workflows/desktop-rs.yml`: los instaladores de Linux, macOS y
  Windows no se han generado ni probado.
- Probar el arranque con la imagen Docker real (solo se probó con un `docker` falso).
- Probar Webhook.site contra el servicio real.
- Probar los diálogos nativos de abrir/guardar y los imports muy grandes.
- La mayoría de páginas solo están en español, como en Python; se traducen la
  shell, Intercept y MCP.
- La paleta no ordena por relevancia, igual que en Python.
- Decidir cuándo este binario sustituye a la app PySide6 en `desktop.yml`.

## Limitaciones del backend (afectan a las dos apps)

- Las reglas de Session se guardan pero no se aplican al tráfico.
- «Drop all» no avisa a los demás clientes.
- Las cabeceras viajan como diccionario: se pierden las repetidas.
- Repeater (httpx) normaliza `/a/../b` y rechaza un `Content-Length` incorrecto.
- Importar Burp ignora el proyecto de la URL y escribe en el activo.
- Importar JSON no refresca el scope en memoria: editarlo después lo pisa.
- Los nombres de proyecto no se validan (path traversal); este cliente los rechaza.
- `PUT /api/extensions/{name}` reemplaza toda la configuración, sin versión.
- No hay forma de consultar si la intercepción de respuestas está activa.
- Las URLs que acaban en extensión estática (`.png`, `.svg`, `.css`…) no se guardan
  ni se interceptan, tampoco si son un POST (`FILTERED_EXTENSIONS`).
