<p align="center">
  <img src="assets/Blackwire_banner.png" alt="BlackWire" width="260" />
</p>

<h3 align="center">Security from México to all</h3>

<p align="center">
  <img src="https://img.shields.io/badge/status-En_desarrollo-green" alt="Estado" />
  <img src="https://img.shields.io/badge/license-GNU_AGPLv3-blue" alt="License" />
</p>

<p align="center">
  <a href="https://buymeacoffee.com/glitchboi">
    <img src="https://img.shields.io/badge/%E2%98%95%20Buy%20Me%20a%20Coffee-Apoya%20el%20proyecto-FFDD00?style=for-the-badge&logo=buymeacoffee&logoColor=black" alt="Buy Me a Coffee" height="42" />
  </a>
</p>

---

## ¿Qué es BlackWire?

**BlackWire** es un proxy interceptor HTTP/HTTPS de código abierto diseñado para **pruebas de seguridad**, **análisis de tráfico web** y **debugging de aplicaciones**. Ofrece una alternativa ligera, portable y extensible a herramientas como Burp Suite o OWASP ZAP, con una **app de escritorio nativa (Rust/egui)** sobre un potente backend basado en mitmproxy.

> **Nota (v2.0.0):** la interfaz web fue retirada (EOL). La única UI es la app de escritorio nativa; el backend sigue vivo y es consumido por esa app vía REST + WebSocket.

### Por qué BlackWire

- **Para Pentesters**: Interceptor completo, HTTPQL, Collections, Sensitive Discovery
- **Portable**: Sin instalación compleja
- **Extensible**: Sistema de plugins en Python con UI auto-generada
- **Nativo**: App de escritorio Rust/egui, 17 temas, Import/Export compatible con Burp Suite
- **IA-ready**: Servidor MCP integrado para que agentes de IA conduzcan BlackWire

---

## Quick Start

### Desarrollo (desde el código)

```bash
# 1. Clonar e instalar el backend (venv, deps y certificado mitmproxy)
git clone https://github.com/Glitchboi-sudo/Blackwire.git
cd Blackwire
make install

# 2. Arrancar el backend (FastAPI + mitmproxy) en segundo plano
make start

# 3. Lanzar la app de escritorio nativa (requiere Rust en el host)
cargo run --release --manifest-path desktop-rs/Cargo.toml
```

> Los comandos del backend viven en el `Makefile` (`make help`): `make serve` (primer plano),
> `make start`/`make stop`, `make restart`, `make clean`. La app de escritorio también puede
> correr su smoke test headless: `blackwire-desktop --selftest`. Detalles y estado en
> [`desktop-rs/STATE.md`](desktop-rs/STATE.md).

### Versión Desktop (Producción)

**Aplicación standalone con aislamiento Docker completo.** Descárgala de
[Releases](https://github.com/Glitchboi-sudo/Blackwire/releases). Requiere Docker.

**Características:**
-  Aplicación de escritorio nativa (Rust/egui, un solo binario)
-  Backend aislado en Docker (seguridad), gestionado por la propia GUI
-  Servidor MCP integrado (`blackwire-desktop --mcp`) para agentes de IA
-  Bundles para Linux, macOS y Windows

---

## Extensiones

Una extensión es un archivo Python que lee o modifica lo que pasa por el proxy: añadir
cabeceras, reescribir respuestas, marcar tráfico… Blackwire ya incluye **Headers
Injector**, **Match & Replace**, **Rate Limiter** y **Webhook.site**; se activan y
configuran en la página **Extensions**.

### Crea la tuya

1. **Extensions → Nueva extensión…** crea un archivo de ejemplo que ya funciona. También
   puedes crearlo a mano en la carpeta de extensiones:

   | Instalación | Carpeta |
   |---|---|
   | App instalada | `~/Blackwire/extensions/` |
   | Desde el código | `backend/extensions/` |

2. Edítalo:

```python
"""Marca el tráfico de un host con una cabecera."""

from mitmproxy import http

EXTENSION_META = {
    "name": "mark_traffic",  # igual que `name` en la clase
    "title": "Mark Traffic",
    "description": "Añade una cabecera a los requests de un host.",
    "ui_schema": {
        "type": "schema-driven",
        "fields": [
            {"name": "host", "label": "Host", "type": "text", "default": "",
             "help": "Vacío = todos los hosts"},
            {"name": "value", "label": "Valor", "type": "text", "default": "pentest"},
        ],
    },
}


class MarkTraffic:
    name = "mark_traffic"

    def on_request(self, flow: http.HTTPFlow, cfg: dict, full_config: dict) -> None:
        if cfg["host"] in flow.request.pretty_host:
            flow.request.headers["X-Tester"] = cfg["value"]


def register() -> MarkTraffic:
    return MarkTraffic()
```

3. **Detén e inicia el proxy** (barra de estado): carga el código al arrancar.
4. Pulsa **Activar** en la página Extensions. Las opciones salen de `ui_schema`, se
   guardan solas y se aplican al siguiente request, sin reiniciar.

Si algo falla al cargar, la tarjeta muestra el motivo; los errores de ejecución salen en
**Proxy → Console** y el tráfico sigue su curso.

- **Alcance**: solo el tráfico del proxy. No pasan por las extensiones los envíos de
  Repeater, Intruder y demás herramientas, ni los GET a archivos estáticos.
- **No bloquees** dentro de una extensión (`time.sleep`, peticiones de red): detienes todo
  el proxy.
- **Es código con acceso a todo tu tráfico**: instala solo extensiones que hayas leído.

Campos, hooks y más ejemplos en la
[wiki](https://github.com/Glitchboi-sudo/Blackwire/wiki/07-Sistema-de-Extensiones).

---

## Features Principales

### Core
- **Proxy Interceptor** - Captura y modifica HTTP/HTTPS en tiempo real
- **Repeater** - Reenvía y modifica requests con historial, o envía HTTP crudo byte a byte
- **Intruder** - Fuzzing con grep match/extract y detección de respuestas anómalas
- **HTTPQL** - Filtrado avanzado con lenguaje de consulta tipo SQL
- **Scope & Filters** - Reglas include/exclude con regex

### Análisis
- **Site Map** - Vista en árbol de hosts y endpoints
- **Compare** - Diff visual lado a lado con algoritmo LCS
- **Sensitive Discovery** - Escaneo de secrets con 50+ patrones + Shannon Entropy
- **JWT Analyzer** - Decodifica JWTs con doc de ataques comunes

### Herramientas
- **Authorization** - Repite requests como otros usuarios y sin sesión para hallar IDOR/BOLA
- **Findings** - Hallazgos con severidad y evidencia, exportables a Markdown y JSON
- **Cipher** - 100+ operaciones encadenables (Base64, hashing, crypto, etc.)
- **Collections** - Workflows con variables JSONPath; importa OpenAPI, Postman y GraphQL
- **Session** - Extracción de tokens con regex y login automático al caducar la sesión
- **WebSocket Viewer** - Captura y reenvío de frames WS

### Extensibilidad
- **Extensiones** - Plugins en Python con formulario generado desde `ui_schema`
- **Servidor MCP** - Expón BlackWire a agentes de IA (`blackwire-desktop --mcp`)

### Integración
- **Burp Suite** - Import/Export compatible con formato XML
- **Git Integration** - Control de versiones integrado
- **17 Temas** - GitHub Dark, Dracula, Nord, Tokyo Night, Gruvbox, Solarized, etc. (conmutables en caliente + densidad)
- **100% Portable** - Sin rutas hardcoded, funciona desde cualquier directorio

### Formato de los hallazgos

El export JSON no depende de ninguna plantilla, para que cualquier generador de reportes
pueda leerlo:

```json
{
  "format": "blackwire-findings",
  "version": 1,
  "project": "demo",
  "redacted": true,
  "findings": [{
    "title": "...", "severity": "high", "status": "open", "target": "...",
    "cvss": "", "cwe": "CWE-639", "description": "...", "steps": "...",
    "impact": "...", "remediation": "...",
    "evidence": [{"note": "...", "request": {}, "response": {}}]
  }]
}
```

`evidence` son los pasos del ataque, en orden. `severity`: `critical`, `high`, `medium`,
`low`, `info`. `status`: `open`, `confirmed`, `fixed`, `accepted`, `false_positive`. Con `redacted` se tachan las credenciales
reconocibles; revisa el archivo antes de compartirlo.

## Contribuir

Este proyecto es **espacio abierto para aprender y construir juntos**. Contribuciones bienvenidas:

- **Bugs**: Reporta issues con pasos para reproducir
- **Features**: Propón nuevas funcionalidades
- **Extensions**: Crea plugins para automatización/testing
- **Temas**: Agrega esquemas de color
- **Docs**: Mejora documentación y ejemplos

**Proceso:**
1. Fork el repositorio
2. Crea branch: `git checkout -b feature/mi-feature`
3. Commit cambios: `git commit -m "feat: descripción"`
4. Push: `git push origin feature/mi-feature`
5. Abre Pull Request

---

## Troubleshooting
### Problemas Comunes

**Puerto en uso:**
```bash
make stop
# o
lsof -i :5000 && kill <PID>
```

**Certificado SSL no funciona:**
```bash
rm -rf ~/.mitmproxy
make cert
```

**La app de escritorio no conecta:** asegúrate de que el backend esté arriba
(`make start`) y responda en `http://localhost:5000`.

**Un script o skill recibe `401` de la API:** desde la v2.5.1 la API de la app
instalada solo escucha en `127.0.0.1` y pide un token, que la app guarda junto a sus
ajustes (en Linux, `~/.config/blackwire/api-token`):

```bash
curl -H "X-Blackwire-Token: $(cat ~/.config/blackwire/api-token)" \
  http://127.0.0.1:5000/api/requests?limit=5
```

`BLACKWIRE_API_BIND=0.0.0.0` vuelve a publicar la API en la red (sigue pidiendo token).
---

## Créditos

Proyecto inspirado en [Burp Suite](https://portswigger.net/burp), [OWASP ZAP](https://www.zaproxy.org/), [mitmproxy](https://mitmproxy.org/) y [Caido](https://caido.io/).

Creado por **[Erik Alcantara](https://www.linkedin.com/in/erik-alc%C3%A1ntara-covarrubias-29a97628a/)**.
Gracias por el apoyo de **[Lychi3](https://www.linkedin.com/in/carlos-polanco-maga%C3%B1a-ab1256318/)**

**Tecnologías:**
- [mitmproxy](https://mitmproxy.org/) — Motor de proxy
- [FastAPI](https://fastapi.tiangolo.com/) — Backend API
- [egui](https://github.com/emilk/egui) — App de escritorio nativa
- [PyInstaller](https://pyinstaller.org/) — Empaquetado de escritorio
- [MCP](https://modelcontextprotocol.io/) — Servidor para agentes de IA
- [SQLite](https://www.sqlite.org/) — Base de datos

---

<div align="center">

Made with ❤️ in México

</div>
