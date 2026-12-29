//! Tab Wiki: documentación in-app estática (Ayuda → Guía integrada).

use crate::ctx::AppCtx;

use super::Tab;

struct WikiPage {
    id: &'static str,
    title: &'static str,
    md: &'static str,
}

static WIKI_PAGES: &[WikiPage] = &[
    WikiPage {
        id: "intro",
        title: "Introducción",
        md: INTRO_MD,
    },
    WikiPage {
        id: "quickstart",
        title: "Primeros pasos",
        md: QUICKSTART_MD,
    },
    WikiPage {
        id: "features",
        title: "Funcionalidades",
        md: FEATURES_MD,
    },
    WikiPage {
        id: "httpql",
        title: "HTTPQL",
        md: HTTPQL_MD,
    },
    WikiPage {
        id: "extensions",
        title: "Addons",
        md: EXTENSIONS_MD,
    },
    WikiPage {
        id: "troubleshooting",
        title: "Solución de problemas",
        md: TROUBLESHOOTING_MD,
    },
];

const INTRO_MD: &str = r#"# Introducción

**BlackWire** es un proxy interceptor HTTP/HTTPS de código abierto para pruebas de seguridad, análisis de tráfico web y debugging de aplicaciones. Es una alternativa ligera, portable y extensible a Burp Suite u OWASP ZAP.

## Concepto central

BlackWire se sitúa **entre tu navegador (o dispositivo) y el servidor**, actuando como intermediario. Todo el tráfico HTTP/HTTPS pasa a través de él, lo que te permite:

- **Capturar** cada request y response en tiempo real.
- **Inspeccionar** headers, bodies, cookies, tokens y status codes.
- **Modificar** el tráfico al vuelo (interceptación) o reenviarlo modificado (Repeater).
- **Analizar** patrones de datos sensibles, tokens JWT y diferencias entre respuestas.

El motor de interceptación es **mitmproxy**. Para ver tráfico HTTPS descifrado necesitas confiar en el certificado CA de mitmproxy (ver *Primeros pasos*).

## Qué ofrece

- **Interceptor** con control total sobre requests/responses y varios modos de proxy.
- **HTTPQL**, lenguaje de consulta para filtrar el historial de tráfico.
- **Repeater**, **Intruder**, **Collections** y **Session Rules** para testing iterativo y automatizado.
- **Sensitive Discovery** (50+ patrones de secrets + entropía de Shannon).
- **Decoder** (recetas Cipher encadenables y JWT) y visor de **WebSocket**.
- **Macros** de sesión, **Match & Replace**, **Asset Profile** y **Webhook.site**.
- **Comparer** con diff visual, **Site Map** jerárquico e **import/export** compatible con Burp Suite.
- **Addons en Python** desde un catálogo aparte, con formularios y acciones propias.
- Servidor **MCP** para usar Blackwire desde agentes de IA (`--mcp`).

## Organización del trabajo

Cada **proyecto** es un workspace aislado con su propia base de datos SQLite (`projects/{nombre}/blackwire.db`). Contiene su historial HTTP, requests de Repeater, collections, session rules, filter presets, configuración de scope y commits de Git.

Crea, cambia o elimina proyectos desde la página **Projects** (eliminar borra todos sus datos de forma permanente). También puedes crearlos y cambiar de uno a otro desde el menú **Archivo** o con el selector de la barra de estado.

## La ventana

Esta guía nombra los menús y botones en español; el idioma se elige en *View → Language* (Ver → Idioma).

- **Menú Archivo**: refrescar el historial, proyectos, exportar/importar, apagar el backend y salir.
- **Menú Herramientas**: proxy, Intercept, MCP, enviar el request actual a otra herramienta y *Navegar a*.
- **Menú Ver**: paleta de comandos, tema, densidad, idioma (inglés, español o portugués) y layouts de la página Proxy.
- **Menú Ayuda**: documentación, esta guía y los atajos de teclado.
- **Barra lateral**: las páginas, agrupadas en Configuración, Tráfico y Herramientas.
- **Barra de estado** (abajo): proyecto, proxy, Intercept, navegador, MCP y conexión en vivo.

## Atajos

| Atajo | Acción |
|-------|--------|
| `Ctrl+K` | Paleta de comandos |
| `F5` | Refrescar el historial |
| `Ctrl+L` | Ir al filtro HTTPQL |
| `Ctrl+I` | Activar o desactivar Intercept |
| `Ctrl+R` | Enviar el request actual al Repeater |
| `Ctrl+Shift+J` | Enviar el request actual al Intruder |
| `Ctrl+S` | Guardar la pestaña del Repeater |
| `Ctrl+Enter` | Enviar (en el Repeater) |
| `Ctrl+Shift+P` | Ir al historial HTTP |

En el historial, con una fila seleccionada y fuera de un campo de texto: `S` la guarda, `T` edita sus etiquetas, `N` su nota y las flechas cambian de fila. Filtra después con `tag:idor`, `note:texto` o `source:repeater`.

Son los valores de fábrica: todos los de la tabla menos `Ctrl+Enter` se cambian en **Ayuda → Atajos de teclado…**.
"#;

const QUICKSTART_MD: &str = r#"# Primeros pasos

Captura tu primera petición en pocos minutos. BlackWire ya está corriendo; solo hay que arrancar el proxy y apuntar tu navegador hacia él.

## 1. Crear un proyecto

En la pestaña **Projects** crea un proyecto nuevo, ingresa un nombre y confírmalo.

## 2. Iniciar el proxy

1. En la barra de estado (abajo), pulsa **▶ Start**.
2. El proxy queda escuchando en el puerto configurado (por defecto **8080**).

El botón **⚙** cambia el puerto, el modo y la dirección de escucha.

## 3. Configurar el navegador

Lo más rápido es el botón **Navegador** de la barra de estado (`Ctrl+Shift+B`): abre Chromium ya apuntando al proxy y confiando en el CA, sin tocar tu perfil habitual. Con él puedes saltarte el paso 4.

Para usar otro navegador, apunta la configuración de proxy de tu navegador (o del sistema) hacia BlackWire:

| Campo | Valor |
|-------|-------|
| HTTP Proxy | `localhost` |
| Puerto | `8080` |
| HTTPS | Marca "usar también para HTTPS" |

- **Firefox**: Preferences → Network Settings → *Manual Proxy Configuration*.
- **FoxyProxy**: crea un proxy `localhost:8080`, tipo HTTP, y actívalo.
- **Proxy del sistema (GNOME)**: `gsettings set org.gnome.system.proxy mode 'manual'` (host `localhost`, puerto `8080`).

> Consejo: usa un navegador o perfil dedicado para las pruebas, así no enrutas tu navegación habitual por el proxy.

## 4. Instalar el certificado CA (para HTTPS)

Para ver tráfico HTTPS descifrado, tu navegador o sistema debe confiar en el certificado CA de mitmproxy, ubicado en:

```
~/.mitmproxy/mitmproxy-ca-cert.pem
```

**Firefox**: Preferences → Privacy & Security → Certificates → View Certificates → *Authorities* → *Import* → selecciona el `.pem` → marca "Trust this CA to identify websites".

**Chrome/Chromium**: Settings → Privacy and Security → Security → Manage Certificates → *Authorities* → *Import* → selecciona el `.pem` → marca "Trust this certificate for identifying websites".

**A nivel de sistema (Linux):**

```bash
# Ubuntu/Debian
sudo cp ~/.mitmproxy/mitmproxy-ca-cert.pem /usr/local/share/ca-certificates/mitmproxy.crt
sudo update-ca-certificates

# Fedora/RHEL
sudo cp ~/.mitmproxy/mitmproxy-ca-cert.pem /etc/pki/ca-trust/source/anchors/
sudo update-ca-trust

# Arch Linux
sudo trust anchor ~/.mitmproxy/mitmproxy-ca-cert.pem
```

> Si la interceptación HTTPS deja de funcionar (certificado corrupto o caducado), regenera el CA borrando `~/.mitmproxy` y volviéndolo a generar.

## 5. Capturar e inspeccionar

1. Navega en tu navegador configurado (ej. `http://example.com`).
2. Abre **Proxy → HTTP history**: verás cada request en tiempo real (id, método, status, URL y hora).
3. Haz clic en una request: debajo se muestran **Request** y **Response** lado a lado, con las vistas *Pretty*, *Raw*, *Hex* y *Render*, y búsqueda con `Ctrl+F`. *Render* dibuja la página como un navegador, sin ejecutar JavaScript ni usar la red (requiere Chromium o Chrome).

## 6. Reenviar al Repeater

Clic derecho en una request → *Enviar al Repeater* (o `Ctrl+R`). Se abre en una pestaña nueva del **Repeater**: modifícala y pulsa **Enviar** (`Ctrl+Enter`).

## 7. Interceptar en vivo (opcional)

Ve a **Proxy → Intercept** y activa *Intercept* (`Ctrl+I`). Cada request en scope se pausa: edítala y pulsa **Reenviar modificado**, déjala pasar con **Reenviar** o descártala con **Descartar**.
"#;

const FEATURES_MD: &str = r#"# Funcionalidades

## Proxy Interceptor

Captura, inspecciona y modifica tráfico HTTP/HTTPS en tiempo real. Modos: **regular** (estándar), **upstream** (cadena de proxies), **socks5** y **transparent**.

La página **Proxy** reúne *HTTP history*, *Intercept*, *WebSocket* y *Console* (los logs del proxy).

Con **Intercept** activo, cada request en scope se pausa y se edita como texto: método y URL, headers, línea en blanco y body.

- **Reenviar** la deja pasar sin cambios; **Reenviar modificado** aplica solo lo que editaste; **Descartar** la corta.
- *Interceptar su respuesta* pausa también la respuesta de ese request. *Resp intercept* pausa todas las respuestas en scope (requiere Intercept activo).
- *Acciones en lote* reenvía o descarta toda la cola.

**Scope Rules** definen qué tráfico interceptar mediante reglas **Include** (solo URLs que coincidan) y **Exclude** (ignorar coincidencias), con patrones tipo `*.example.com/*` o regex. Los cambios de scope se aplican también al historial ya capturado.

## Repeater

Reenvía requests a mano, en pestañas independientes. Las pestañas se arrastran para ordenarlas, se renombran con doble clic y se añaden con **+**.

- El request se edita completo, como texto: `MÉTODO URL`, headers, línea en blanco y body. También puedes pegar uno copiado de otra herramienta (`GET /ruta HTTP/1.1` con su `Host`).
- *Actualizar Content-Length* ajusta el header al enviar; desmárcalo para mandarlo como está escrito.
- *Seguir redirects* los sigue automáticamente y muestra la cadena. Sin marcar, **Follow →** sigue el redirect recibido, sin llevar cookies ni credenciales a otro origen.
- *HTTP crudo* envía exactamente lo escrito, solo por HTTP/1.1: sin añadir `Host` ni corregir cabeceras. Con *Body con CRLF* los saltos del body salen como `\r\n`, necesario para request smuggling. Si llega más de una respuesta, se muestra a continuación.
- **◀ ▶** recorren los envíos de la pestaña. *Pretty* y *Minify* reformatean el body JSON.
- `Ctrl+Enter` envía. `Ctrl+S` guarda la pestaña en el proyecto, con su historial; *Autoguardar* lo hace después de cada envío.
- Al cerrar una pestaña guardada eliges si borrarla también del proyecto. Las que solo cierres se reabren desde *Guardadas*.

## Intruder

Fuzzing automatizado: define posiciones de payload dentro de un request base y ejecuta un conjunto de valores para probar múltiples variantes. Envía un request desde el historial con clic derecho → *Enviar al Intruder* (`Ctrl+Shift+J`) y revisa los resultados por status y tamaño de respuesta.

- **Análisis**: un patrón por línea. *Match* marca las respuestas que lo contienen; *Extract* añade una columna con el primer grupo capturado. Se pueden cambiar con el ataque terminado.
- *Solo anomalías* deja las respuestas que se apartan del resto por status, longitud, tiempo o coincidencias.

## Authorization

Busca controles de acceso rotos (IDOR/BOLA): repite cada request con la sesión de otro usuario y sin sesión, y compara las respuestas.

- Añade una identidad con la `Cookie` o el `Authorization` de otro usuario.
- **Probar historial** usa los requests del proxy en scope; *Automático* prueba los nuevos mientras navegas. También con clic derecho → *Probar autorización*.
- **Mismo contenido** = probable fallo; **Revisar** = parecido, decide tú; **Bloqueado** = bien protegido.
- POST, PUT, PATCH y DELETE se omiten salvo que los incluyas: pueden modificar datos.

## Findings

Hallazgos con severidad, estado, textos y evidencia. Clic derecho en un request → *Crear hallazgo…*, o desde Repeater, Intruder y Authorization. La evidencia es una copia: borrar el historial no la afecta.

Un hallazgo puede **encadenar varios requests en orden**, por ejemplo login → crear recurso → leerlo como otro usuario:

- En el hallazgo, *Añadir requests…*: busca en el historial y haz clic en cada uno en el orden del ataque.
- En el historial, marca las casillas (Ctrl+clic, o Mayús+clic para un rango) y pulsa *Crear hallazgo…*. Las marcas se conservan al cambiar de filtro y salen en orden cronológico.
- ▲ ▼ cambian el orden y la nota explica qué demuestra cada paso. El export numera los pasos.

**Exportar** genera Markdown o JSON. *Ocultar credenciales* tacha cookies, tokens y contraseñas reconocibles, pero no datos personales: revisa el archivo antes de compartirlo.

## Issues

Avisos que encuentran los addons, sin repetirse. Con **Crear hallazgo…** pasan a Findings con su request; **Descartar** los oculta, y no vuelven aunque el addon los encuentre otra vez.

## HTTP history y Site Map

- **HTTP history**: tabla cronológica de todas las requests, filtrable con HTTPQL. El menú contextual (clic derecho) permite enviarla al Repeater, Intruder, Collections, Decoder o Comparer, copiar la URL o el comando cURL, descargarla para SQLMap, abrirla en el navegador, guardarla y eliminarla.
- **Site Map**: está dentro de *HTTP history*, junto a *Requests*. Muestra en árbol los endpoints de las requests listadas, así que respeta el filtro activo.

## Collections

Agrupa requests en secuencias ejecutables con extracción y sustitución de variables.

- Añade requests desde el historial (*Añadir a Collection*).
- **Importar** crea una colección desde OpenAPI, Swagger, Postman o un esquema GraphQL. Los parámetros quedan como `{{nombre}}`: dales valor en **Session**.
- **Extracción de variables**: source `body` o `header`, y `Path` con sintaxis **JSONPath** (ej. `$.data.token`).
- **Uso**: referencia variables en requests posteriores con `{{nombre}}`.
- Ejecuta paso a paso con **Send Next**; el panel *Variables* muestra los valores en tiempo real.

Ejemplo: Login extrae `$.token` → `{{auth_token}}`, y el siguiente request lo usa en `Authorization: Bearer {{auth_token}}`.

## Session Rules

En la página **Session**. Automatiza la extracción de valores desde responses (o requests) mediante regex. Configura *When* (`response`/`request`), *Target* (`body`/`headers`), el patrón regex con grupo de captura y el nombre de variable. Las reglas se aplican al tráfico en scope que pasa por el proxy y a lo que envían las herramientas; el último valor se usa como `{{var}}` en Repeater, Intruder, Collections y Macros. La página muestra el *Valor actual* de cada una, y permite fijar variables a mano.

**Sesión automática**: elige la macro de login. Cuando un request que usa `{{variables}}` recibe un `401` (o el patrón que indiques), se ejecuta la macro y se repite el request una vez.

## Sensitive Discovery

Escanea el historial en busca de secrets y datos sensibles (el análisis se hace en la propia app; nada sale de tu equipo).

- **Detecta**: AWS keys, private keys (RSA/SSH/PGP), API tokens (GitHub, Stripe, Slack, etc.), database URLs, JWT/OAuth/Bearer tokens, credenciales cloud y PII (emails, tarjetas con validación Luhn, teléfonos).
- **Shannon Entropy Filter**: reduce falsos positivos midiendo la aleatoriedad de los strings. `2.5–3.0` = más resultados; `3.5` (default) = balance; `4.0–4.5` = alta precisión.
- **Uso**: página **Sensitive** → *Escanear* → sube el umbral de entropía si hay demasiados falsos positivos.

## JWT

Clic derecho sobre un token en cualquier request, response o editor → **JWT → Decoder**; si hay varios, **JWT en el texto** los lista. El mismo menú envía lo seleccionado a Decoder, Comparer, Repeater o Intruder.

Página **Decoder** → **JWT**. Decodifica header, payload y signature, y vuelve a componer el token con los cambios (sin firmarlo de nuevo).

## Cipher

Página **Decoder** → **Cipher**. Encoder/decoder visual con recetas encadenables. Pega datos, añade operaciones y el output se actualiza automáticamente. Categorías: **Encoding** (Base64, URL, Hex), **Hashing** (MD5, SHA, HMAC), **Compression** (Gzip, Zlib), **Encryption** (AES, DES/3DES, RC4, ChaCha20, XOR), y **String Operations**.

## WebSocket Viewer

Página **Proxy** → **WebSocket**. Lista conexiones WebSocket, muestra frames en ambas direcciones (↑ enviado, ↓ recibido) con tipo/timestamp/longitud/contenido, y permite reenviar frames editados.

## Comparer

Diff lado a lado. En el historial, marca dos requests con *Comparar: fijar A* y *Comparar: fijar B* y ve a la página **Comparer**. Verde = añadido, rojo = eliminado.

## Import / Export

Desde el menú **Archivo** o la página **Projects**: exporta el proyecto en **JSON** (completo) o **Burp XML**; importa **JSON** (combinar con el proyecto o reemplazar su contenido) o **Burp XML**.

## MCP (agentes de IA)

El mismo ejecutable incluye un servidor MCP por stdio: `blackwire-desktop --mcp`. Permite a un cliente de IA buscar y reenviar requests, lanzar Intruder, usar Collections, probar autorización y registrar hallazgos.

1. **Herramientas → MCP → Copiar config** (también en la barra de estado) y pégala en la configuración de tu cliente.
2. Activa la puerta con **Activar** en la barra de estado (`Ctrl+Shift+M`). Con la puerta cerrada, las herramientas se rechazan.

> El tráfico interceptado puede contener credenciales vivas: activa la puerta solo mientras la necesites.
"#;

const HTTPQL_MD: &str = r#"# HTTPQL

Escribe en el campo *Filtro* de **Proxy → HTTP history** (`Ctrl+L`). El botón **?** tiene ejemplos listos para usar.

## Buscar texto

Escribe lo que buscas, sin más: `invalid token`, `Authorization: Bearer` o `eyJ[a-z]+`. Se busca en la **URL, los headers y el body**, de la request y de la response, sin distinguir mayúsculas.

- Si es un regex válido se usa como regex, y también se busca literal: `/login?id=7` se encuentra a sí mismo.
- Entre comillas dobles (`"a.b?"`) es siempre literal.
- La línea bajo el filtro indica cómo se ha entendido.

## Condiciones rápidas

| Ejemplo | Encuentra |
|---------|-----------|
| `status:404`, `status:4xx`, `status:401,403`, `status:400-499` | Por código de respuesta |
| `method:post` | Por método |
| `host:api`, `path:/v1/`, `query:id=` | Texto o regex en esa parte de la URL |
| `ext:js`, `port:8443`, `tls:true` | Extensión, puerto, HTTPS |
| `size>10k` | Tamaño de la respuesta |
| `req:token`, `resp:error` | Texto solo en la request o en la response |

Varias condiciones seguidas se combinan con `AND`, y se pueden mezclar con texto: `status:200 password`. Para excluir, `NOT ext:js` o `-ext:js`.

## Sintaxis completa

```
campo operador valor
```

También se aceptan `campo.operador:valor` (`resp.code.gte:400`) y símbolos (`resp.code >= 400`, `req.path ~ ^/api`).

## Campos

**Request:**

| Campo | Descripción |
|-------|-------------|
| `req.method` | Método HTTP (GET, POST…) |
| `req.host` | Hostname |
| `req.path` | Path + query string |
| `req.port` | Puerto |
| `req.ext` | Extensión de archivo (`js`, `css`) |
| `req.query` | Query string completo |
| `req.raw` | Request completo (headers + body) |
| `req.len` | Tamaño del request |
| `req.tls` | Boolean: si usa HTTPS |

**Response:** `resp.code` (status), `resp.raw` (response completo), `resp.len` (tamaño).

## Operadores

**String**: `eq` (igual), `ne` (distinto), `cont` (contiene), `ncont` (no contiene), `like`/`nlike` (case-insensitive), `regex`/`nregex`.

**Numéricos**: `eq`, `ne`, `gt`, `gte`, `lt`, `lte`.

**Lógicos**: `AND`, `OR`, `NOT`, y paréntesis para agrupar.

## Ejemplos

```httpql
req.method eq GET
req.host cont example.com
resp.code gte 400
req.method eq POST AND resp.code eq 200
req.path regex /api/v[0-9]+/users
NOT req.host cont google.com
(req.method eq POST OR req.method eq PUT) AND resp.code lt 300
req.ext eq js
resp.len gt 10000
req.tls eq true
```

## Filter Presets

El menú **Presets**, junto al filtro, ofrece presets predefinidos (errores, solo GET/POST, 2xx/3xx). *Guardar filtro actual…* añade los tuyos al proyecto.
"#;

const EXTENSIONS_MD: &str = r#"# Addons

Un addon es código Python que lee o modifica lo que pasa por el proxy, o que añade acciones al historial. Blackwire no trae ninguno: se instalan desde el **Catálogo** de la página **Extensions**.

- **Catálogo**: *Ver código* antes de *Instalar*. Se instalan inactivos.
- **Instalados**: *Activar* es por proyecto. Las opciones se guardan solas y se aplican al siguiente request.
- **Desinstalar** conserva la configuración. Si habías cambiado el código, se mueve a `.trash` en la carpeta de addons.

## Crear uno

1. **Nuevo…** crea una carpeta con `addon.json`, `main.py` y `README.md`, y la abre.
2. Edita `main.py`. Los cambios se aplican al guardar, sin reiniciar el proxy.
3. Pulsa **Activar**, y **Depurar** para ver qué hace.

```python
FIELDS = [
    {"name": "host", "label": "Host", "type": "text", "default": "",
     "help": "Vacío = todos los hosts"},
    {"name": "value", "label": "Valor", "type": "text", "default": "pentest"},
]


def on_request(flow, cfg):
    if cfg["host"] in flow.request.pretty_host:
        flow.request.headers["X-Tester"] = cfg["value"]
```

## Funciones

Define solo las que necesites, normales o `async def`. `flow` es un `mitmproxy.http.HTTPFlow` y `cfg`, las opciones del addon con sus valores por defecto.

| Función | Cuándo |
|------|--------|
| `on_load(cfg)` | Al cargarse, también si está inactivo |
| `on_request(flow, cfg)` | Antes de Intercept y de enviar el request |
| `on_response(flow, cfg)` | Al recibir la respuesta |
| `on_websocket_message(flow, cfg)` | Con cada mensaje WebSocket |
| `on_send(request, cfg)` | Antes de cada envío de Repeater, Intruder, Collections y Macros |
| `on_action(action, request, cfg)` | Al elegir una de sus acciones |

`on_send` recibe `method`, `url`, `headers`, `body` y `source`, o `raw` y `url` en modo crudo. Cambia ese diccionario o devuelve otro. Si lanza un error, no se envía nada y se muestra el motivo.

`ORDER = 50` decide el turno entre addons: menor va antes.

## Acciones

Aparecen en el menú **Addons** si el addon está activo.

```python
ACTIONS = [{"id": "resumen", "label": "Resumir request"}]


def on_action(action, request, cfg):
    return f"{request['method']} {request['url']}"
```

`request` lleva `id`, `method`, `url`, `headers`, `body`, `response_status`, `response_headers` y `response_body`. Devuelve un texto, que se muestra en una ventana, o `{"request": {...}}` para abrirlo en el Repeater. Tiene 20 segundos y corre en un proceso aparte.

`scope` dice sobre qué actúa, y así dónde aparece:

| `scope` | Recibe | Aparece en |
|---|---|---|
| `request` | Un request | Clic derecho en el historial |
| `requests` | Una lista | Requests marcados del historial |
| `finding` | Un hallazgo con su evidencia | Findings |
| `project` | `None` | Botones en la tarjeta del addon |

Con `"long": True` no hay límite de tiempo: se ve el progreso y se puede detener. Con `"each": "campo"` la acción se repite por cada fila de un campo `list`.

## Hablar con Blackwire

Si `on_action` es `async def` y acepta un cuarto argumento, `bw`, puede usar:

| Llamada | Qué hace |
|---|---|
| `await bw.send(request)` | Envía dentro del scope y devuelve la respuesta |
| `async for r in bw.history(after=0, search="")` | Recorre el historial |
| `await bw.issue(title, severity, detail, url, request_id, key=...)` | Avisa en **Issues**. La misma `key` no se repite |
| `await bw.get(nombre)` y `bw.set(nombre, valor)` | Guarda datos en el proyecto |
| `bw.log(...)` y `bw.progress(hechos, total, texto)` | Informa de cómo va |
| `await bw.allowed(url)` y `bw.save(intercambio)` | Para quien envía con sus propios sockets |

Devolver `{"run": {"command": [...], "files": {...}}}` pide ejecutar un programa en tu equipo. Blackwire muestra el comando y no lo ejecuta hasta que lo aceptas. `{dir}` es una carpeta temporal con `files`, y `{proxy}`, el proxy de la app.

## Opciones

`FIELDS` es el formulario, y cada campo una clave de `cfg`. Tipos: `text`, `password`, `textarea`, `number` (`min`, `max`), `checkbox`, `select` (`options`), `list` y `note`.

- Todos admiten `label`, `default` y `help`; los de texto, `placeholder`.
- `list` es una tabla editable: `fields` son sus columnas y `add`, el texto del botón.
- `show_if: {"campo": valor}` lo muestra solo si otro campo vale eso.

## Depurar

- Lo que escribas con `print()` o `logging`, los errores con su línea, y los tiempos.
- **Probar** pasa un request del historial por el addon y muestra qué cambia. No envía nada.

## Objeto Flow

```python
flow.request.method / url / pretty_host / port / path
flow.request.headers        # dict-like
flow.request.content        # bytes;  flow.request.text -> str
flow.response.status_code / headers / content / text
```

## Ten en cuenta

- Las funciones del proxy no ven los GET a archivos estáticos, ni lo que envían las herramientas: para eso está `on_send`.
- No bloquees (`time.sleep`, peticiones de red): detienes todo el proxy. Con `async def` puedes esperar.
- La app instalada solo trae la biblioteca estándar, mitmproxy y las dependencias del backend.
- Es código con acceso a todo tu tráfico: instala solo addons que hayas leído.
- Los `.py` sueltos con `EXTENSION_META` y `register()` siguen funcionando.
"#;

const TROUBLESHOOTING_MD: &str = r#"# Solución de problemas

## HTTPS no se descifra / certificado no funciona

1. Reinstala el certificado CA: borra `~/.mitmproxy` y regenéralo, luego reinstálalo en el navegador/sistema (ver *Primeros pasos*).
2. Verifica que está instalado:
   - Firefox: Preferences → Certificates → View Certificates → *Authorities* → busca "mitmproxy".
   - Chrome: `certutil -d sql:$HOME/.pki/nssdb -L | grep mitmproxy`.
3. Revisa la config de proxy del navegador: debe ser `localhost:8080` y con "usar para HTTPS" marcado.

## El proxy no captura tráfico

- **Proxy corriendo**: el indicador *proxy* de la barra de estado debe estar en verde.
- **Config del navegador**: HTTP y HTTPS apuntando a `localhost:8080`.
- **Certificado**: instalado (ver arriba) si es tráfico HTTPS.
- **Scope rules**: página **Scope** → revisa las reglas include/exclude; quítalas temporalmente para descartar que estén filtrando el tráfico.

## Puerto en uso (`Address already in use`)

```bash
lsof -i :5000        # o :8080 — identifica el PID
kill <PID>
```

## La app no conecta con el backend

1. Backend vivo: `curl http://localhost:5000/api/projects`.
2. La pantalla de inicio muestra el error y la ruta del log; pulsa **Reintentar**.
3. Si el backend escucha en otra dirección, arranca la app con `BLACKWIRE_BASE_URL=http://host:puerto`.

## Un addon no aparece o no hace nada

- **No aparece**: su carpeta debe tener `addon.json` y `main.py`, y no empezar por `_` ni por punto. Pulsa **Recargar**.
- **«No se puede cargar»**: la tarjeta muestra el error; suele ser de sintaxis.
- **No hace nada**: comprueba que está *Activo* en este proyecto y abre **Depurar**: ahí se ven las ejecuciones y los errores.
- **El catálogo no carga**: el backend necesita internet para leerlo. Los addons ya instalados funcionan sin conexión.

## Base de datos bloqueada o corrupta

1. Detén y reinicia BlackWire, esperando unos segundos a que se cierren las conexiones.
2. Verifica integridad: `sqlite3 projects/mi-proyecto/blackwire.db "PRAGMA integrity_check;"`.
3. Respalda antes de recuperar: copia el `.db` y usa `.dump` para reconstruirlo.

## No puedo detener el servidor

1. **Archivo → Apagar backend**, o el endpoint de apagado: `curl -X POST http://localhost:5000/api/shutdown`.
2. Localiza y mata el proceso: `ps aux | grep main.py` → `kill <PID>`.
3. Forzar: `pkill -9 -f "python.*main.py"` y `pkill -9 -f mitmproxy`.

---

**Recursos:** código fuente e issues en [github.com/Glitchboi-sudo/Blackwire](https://github.com/Glitchboi-sudo/Blackwire).
"#;

#[derive(Debug, PartialEq)]
enum Block {
    Heading(u8, String),
    Paragraph(String),
    Code(String),
    Quote(String),
    ListItem {
        ordered: Option<usize>,
        indent: usize,
        text: String,
    },
    Table(Vec<Vec<String>>),
    Rule,
}

#[derive(Debug, PartialEq)]
enum Inline {
    Text(String),
    Bold(String),
    Italic(String),
    Code(String),
    Link(String, String),
}

fn is_table_row(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.ends_with('|') && t.matches('|').count() >= 2
}

fn is_table_sep(line: &str) -> bool {
    let t = line.trim();
    is_table_row(t) && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn split_table_row(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(|c| c.trim().to_string())
        .collect()
}

fn parse_heading(line: &str) -> Option<(u8, String)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
        Some((hashes as u8, line[hashes + 1..].trim().to_string()))
    } else {
        None
    }
}

fn is_rule(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 3
        && (t.chars().all(|c| c == '-')
            || t.chars().all(|c| c == '*')
            || t.chars().all(|c| c == '_'))
}

fn parse_list_item(line: &str) -> Option<Block> {
    let indent_spaces = line.len() - line.trim_start().len();
    let t = line.trim_start();
    let (ordered, text) = if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
        (None, rest)
    } else {
        let digits = t.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && t[digits..].starts_with(". ") {
            (t[..digits].parse::<usize>().ok(), &t[digits + 2..])
        } else {
            return None;
        }
    };
    Some(Block::ListItem {
        ordered,
        indent: indent_spaces / 2,
        text: text.trim().to_string(),
    })
}

fn starts_block(lines: &[&str], i: usize) -> bool {
    let line = lines[i];
    line.trim_start().starts_with("```")
        || parse_heading(line).is_some()
        || line.starts_with('>')
        || parse_list_item(line).is_some()
        || (is_table_row(line)
            && (is_table_sep(line) || (i + 1 < lines.len() && is_table_sep(lines[i + 1]))))
}

fn parse_blocks(md: &str) -> Vec<Block> {
    let lines: Vec<&str> = md.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];

        if line.trim_start().starts_with("```") {
            let mut body = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                body.push(lines[i]);
                i += 1;
            }
            i += 1;
            blocks.push(Block::Code(body.join("\n")));
            continue;
        }

        if is_table_row(line) && !is_table_sep(line) && i + 1 < lines.len() && is_table_sep(lines[i + 1]) {
            let mut rows = vec![split_table_row(line)];
            i += 2;
            while i < lines.len() && is_table_row(lines[i]) {
                rows.push(split_table_row(lines[i]));
                i += 1;
            }
            blocks.push(Block::Table(rows));
            continue;
        }

        if let Some((level, text)) = parse_heading(line) {
            blocks.push(Block::Heading(level, text));
            i += 1;
            continue;
        }

        if is_rule(line) {
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }

        if line.starts_with('>') {
            let mut quote = Vec::new();
            while i < lines.len() && lines[i].starts_with('>') {
                quote.push(lines[i].trim_start_matches('>').trim());
                i += 1;
            }
            blocks.push(Block::Quote(quote.join(" ")));
            continue;
        }

        if let Some(item) = parse_list_item(line) {
            blocks.push(item);
            i += 1;
            continue;
        }

        if line.trim().is_empty() {
            i += 1;
            continue;
        }

        let mut para = vec![line.trim()];
        i += 1;
        while i < lines.len() && !lines[i].trim().is_empty() && !starts_block(&lines, i) {
            para.push(lines[i].trim());
            i += 1;
        }
        blocks.push(Block::Paragraph(para.join(" ")));
    }

    blocks
}

fn parse_inline(text: &str) -> Vec<Inline> {
    fn flush(plain: &mut String, out: &mut Vec<Inline>) {
        if !plain.is_empty() {
            out.push(Inline::Text(std::mem::take(plain)));
        }
    }

    let mut out = Vec::new();
    let mut plain = String::new();
    let mut s = text;

    while !s.is_empty() {
        let next = [
            s.find('`').map(|i| (i, '`')),
            s.find('*').map(|i| (i, '*')),
            s.find('[').map(|i| (i, '[')),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|(i, _)| *i);

        let Some((i, marker)) = next else {
            plain.push_str(s);
            break;
        };

        match marker {
            '`' => {
                plain.push_str(&s[..i]);
                let after = &s[i + 1..];
                match after.find('`') {
                    Some(end) => {
                        flush(&mut plain, &mut out);
                        out.push(Inline::Code(after[..end].to_string()));
                        s = &after[end + 1..];
                    }
                    None => {
                        plain.push('`');
                        s = after;
                    }
                }
            }
            '*' => {
                let rest = &s[i..];
                if let Some(after) = rest.strip_prefix("**") {
                    if let Some(end) = after.find("**") {
                        plain.push_str(&s[..i]);
                        flush(&mut plain, &mut out);
                        out.push(Inline::Bold(after[..end].to_string()));
                        s = &after[end + 2..];
                        continue;
                    }
                }
                if let Some(after) = rest.strip_prefix('*') {
                    if !after.starts_with('*') {
                        if let Some(end) = after.find('*') {
                            if end > 0 {
                                plain.push_str(&s[..i]);
                                flush(&mut plain, &mut out);
                                out.push(Inline::Italic(after[..end].to_string()));
                                s = &after[end + 1..];
                                continue;
                            }
                        }
                    }
                }
                plain.push_str(&s[..i + 1]);
                s = &s[i + 1..];
            }
            _ => {
                if let Some(rel) = s[i..].find("](") {
                    let label = &s[i + 1..i + rel];
                    let after = &s[i + rel + 2..];
                    if let Some(pend) = after.find(')') {
                        plain.push_str(&s[..i]);
                        flush(&mut plain, &mut out);
                        out.push(Inline::Link(label.to_string(), after[..pend].to_string()));
                        s = &after[pend + 1..];
                        continue;
                    }
                }
                plain.push_str(&s[..i + 1]);
                s = &s[i + 1..];
            }
        }
    }

    flush(&mut plain, &mut out);
    out
}

fn render_segments(ui: &mut egui::Ui, text: &str, weak: bool) {
    for seg in parse_inline(text) {
        match seg {
            Inline::Text(t) => {
                let rt = egui::RichText::new(t);
                ui.label(if weak { rt.weak() } else { rt });
            }
            Inline::Bold(t) => {
                let rt = egui::RichText::new(t).strong();
                ui.label(if weak { rt.weak() } else { rt });
            }
            Inline::Italic(t) => {
                let rt = egui::RichText::new(t).italics();
                ui.label(if weak { rt.weak() } else { rt });
            }
            Inline::Code(t) => {
                ui.label(egui::RichText::new(t).monospace().color(crate::theme::current().accent));
            }
            Inline::Link(label, url) => {
                ui.hyperlink_to(label, url);
            }
        }
    }
}

fn render_inline(ui: &mut egui::Ui, text: &str, weak: bool) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        render_segments(ui, text, weak);
    });
}

fn render_markdown(ui: &mut egui::Ui, md: &str) {
    for block in parse_blocks(md) {
        match block {
            Block::Heading(level, text) => {
                ui.add_space(if level == 1 { 4.0 } else { 10.0 });
                let size = match level {
                    1 => 22.0,
                    2 => 17.0,
                    _ => 15.0,
                };
                ui.label(egui::RichText::new(text).size(size).strong());
                ui.add_space(2.0);
            }
            Block::Paragraph(text) => render_inline(ui, &text, false),
            Block::Code(code) => {
                egui::Frame::new()
                    .fill(ui.visuals().code_bg_color)
                    .inner_margin(egui::Margin::same(8))
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(code).monospace());
                    });
            }
            Block::Quote(text) => {
                egui::Frame::new()
                    .fill(ui.visuals().code_bg_color)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        render_inline(ui, &text, true);
                    });
            }
            Block::ListItem {
                ordered,
                indent,
                text,
            } => {
                ui.horizontal(|ui| {
                    ui.add_space(indent as f32 * 16.0);
                    let bullet = match ordered {
                        Some(n) => format!("{n}."),
                        None => "•".to_string(),
                    };
                    ui.label(bullet);
                    render_inline(ui, &text, false);
                });
            }
            Block::Table(rows) => {
                ui.add_space(4.0);
                egui::Grid::new(ui.id().with("tbl"))
                    .striped(true)
                    .show(ui, |ui| {
                        for (r, row) in rows.iter().enumerate() {
                            for cell in row {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    if r == 0 {
                                        let plain = cell.replace(['*', '`'], "");
                                        ui.label(egui::RichText::new(plain).strong());
                                    } else {
                                        render_segments(ui, cell, false);
                                    }
                                });
                            }
                            ui.end_row();
                        }
                    });
                ui.add_space(4.0);
            }
            Block::Rule => {
                ui.separator();
            }
        }
    }
}

pub struct WikiTab {
    selected: usize,
}

impl WikiTab {
    pub fn new() -> Self {
        Self { selected: 0 }
    }
}

impl Tab for WikiTab {
    fn ui(&mut self, ui: &mut egui::Ui, _ctx: &AppCtx) {
        egui::Panel::left("wiki_nav")
            .resizable(true)
            .default_size(170.0)
            .size_range(120.0..=280.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Wiki").strong());
                ui.separator();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (i, page) in WIKI_PAGES.iter().enumerate() {
                        if ui.selectable_label(self.selected == i, page.title).clicked() {
                            self.selected = i;
                        }
                    }
                });
            });

        let page = &WIKI_PAGES[self.selected];
        egui::ScrollArea::vertical()
            .id_salt(page.id)
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                ui.add_space(6.0);
                render_markdown(ui, page.md);
                ui.add_space(12.0);
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_heading_levels() {
        assert_eq!(
            parse_heading("# Intro"),
            Some((1, "Intro".to_string()))
        );
        assert_eq!(
            parse_heading("### Sub"),
            Some((3, "Sub".to_string()))
        );
        assert_eq!(parse_heading("#NoSpace"), None);
        assert_eq!(parse_heading("####### demasiado"), None);
    }

    #[test]
    fn code_fence_block() {
        let blocks = parse_blocks("```bash\nsudo x\nsudo y\n```\n");
        assert_eq!(blocks, vec![Block::Code("sudo x\nsudo y".to_string())]);
    }

    #[test]
    fn table_block() {
        let md = "| A | B |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n";
        let blocks = parse_blocks(md);
        assert_eq!(
            blocks,
            vec![Block::Table(vec![
                vec!["A".to_string(), "B".to_string()],
                vec!["1".to_string(), "2".to_string()],
                vec!["3".to_string(), "4".to_string()],
            ])]
        );
    }

    #[test]
    fn list_items_ordered_and_nested() {
        let blocks = parse_blocks("1. uno\n   - anidado\n- simple\n");
        assert_eq!(
            blocks,
            vec![
                Block::ListItem {
                    ordered: Some(1),
                    indent: 0,
                    text: "uno".to_string()
                },
                Block::ListItem {
                    ordered: None,
                    indent: 1,
                    text: "anidado".to_string()
                },
                Block::ListItem {
                    ordered: None,
                    indent: 0,
                    text: "simple".to_string()
                },
            ]
        );
    }

    #[test]
    fn quote_joins_lines() {
        let blocks = parse_blocks("> primera\n> segunda\n");
        assert_eq!(blocks, vec![Block::Quote("primera segunda".to_string())]);
    }

    #[test]
    fn paragraphs_merge_lines() {
        let blocks = parse_blocks("linea uno\nlinea dos\n\notro\n");
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph("linea uno linea dos".to_string()),
                Block::Paragraph("otro".to_string())
            ]
        );
    }

    #[test]
    fn inline_bold_code_link() {
        assert_eq!(
            parse_inline("a **b** `c` [l](https://x)"),
            vec![
                Inline::Text("a ".to_string()),
                Inline::Bold("b".to_string()),
                Inline::Text(" ".to_string()),
                Inline::Code("c".to_string()),
                Inline::Text(" ".to_string()),
                Inline::Link("l".to_string(), "https://x".to_string()),
            ]
        );
    }

    #[test]
    fn inline_italic_and_unclosed() {
        assert_eq!(
            parse_inline("*em* y `sin cerrar"),
            vec![
                Inline::Italic("em".to_string()),
                Inline::Text(" y `sin cerrar".to_string()),
            ]
        );
    }

    #[test]
    fn inline_double_star_not_italic() {
        assert_eq!(
            parse_inline("**x**"),
            vec![Inline::Bold("x".to_string())]
        );
    }

    /// Los atajos que cita la guía deben ser los de fábrica.
    #[test]
    fn documented_shortcuts_exist() {
        let rows = parse_blocks(INTRO_MD).into_iter().find_map(|b| match b {
            Block::Table(rows) => Some(rows),
            _ => None,
        });
        for row in rows.expect("tabla de atajos").iter().skip(1) {
            let keys = row[0].trim_matches('`');
            let known = crate::commands::COMMANDS.iter().any(|c| c.shortcut == keys);
            assert!(known || keys == "Ctrl+Enter", "{keys}");
        }
    }

    #[test]
    fn all_pages_parse_nonempty() {
        for page in WIKI_PAGES {
            let blocks = parse_blocks(page.md);
            assert!(!blocks.is_empty(), "página {} vacía", page.id);
            assert!(
                matches!(blocks[0], Block::Heading(1, _)),
                "página {} no abre con H1",
                page.id
            );
        }
    }
}
