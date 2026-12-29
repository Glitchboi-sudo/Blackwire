Pruebas de autorización, hallazgos con evidencia, HTTP crudo e importación de APIs. Se
recomienda actualizar: hasta la 2.5.0 la API quedaba accesible desde la red, sin
autenticación.

## Nuevo

- **Authorization**: repite los requests como otros usuarios y sin sesión, y señala los
  que devuelven el mismo contenido (IDOR/BOLA). Bajo demanda o en vivo. Lo que modifica
  datos se omite salvo que lo pidas.
- **Findings**: hallazgos con severidad, estado y copias de los requests como evidencia.
  Encadenan varios requests en orden, como pasos del ataque. Se exportan a Markdown y
  JSON, con las credenciales reconocibles tachadas.
- **Sesión automática**: si la sesión caduca, ejecuta tu macro de login y repite el
  request. Las variables también se fijan a mano.
- **Intruder**: *match* y *extract* por regex, y aviso de respuestas anómalas.
- **Repeater**: modo *HTTP crudo*, que envía el texto byte a byte.
- **Collections**: importa OpenAPI, Swagger, Postman y esquemas GraphQL.
- **Extensions**: *Nueva extensión…* crea una plantilla que ya funciona, y la página
  muestra las opciones sin activar, los errores de carga y si falta reiniciar el proxy.
- **MCP**: 17 herramientas nuevas para todo lo anterior.

## Seguridad

- **La API solo escucha en este equipo y pide un token.** Antes, cualquiera en la misma
  red (o una página web abierta en el navegador) podía leer el historial. El proxy
  sigue disponible en la red para capturar móviles.
- **Render y Replay corren aislados**: el JavaScript de una respuesta capturada ya no
  comparte origen con la API.

## Corregido

- Cambiar de proyecto actualiza el proxy: antes seguía con el scope, las extensiones y
  el Intercept del anterior. Una respuesta que llega tarde se guarda en su proyecto.
- El visor WebSocket muestra los frames más recientes; antes se detenía en los primeros
  500. *Cargar anteriores* trae el resto.
- Los mensajes WebSocket grandes ya no se salen de la ventana.
- Las reglas de Session se aplican, y su valor se usa como `{{variable}}` en Repeater,
  Intruder, Collections y Macros.
- Se capturan los POST y PUT a URLs como `/avatar.svg`.
- Las extensiones reciben los valores por defecto que muestra el formulario, y una sin
  configurar ya no se ejecuta si la app la muestra inactiva.
- Las cabeceras repetidas (`Set-Cookie`) se conservan por separado.
- Rutas como `/a/../b` se envían como están escritas.
- Un body con `{{variables}}` sale con el `Content-Length` correcto.

## Mejoras

- Lo que envían Repeater, Intruder, Collections, Macros y MCP queda en el historial con
  su origen (`source:repeater`), incluido cada salto de un redirect.
- Columnas de tipo, tamaño, duración y origen; etiquetas y notas por request, con las
  teclas `S`, `T` y `N` y los filtros `tag:` y `note:`.
- El historial y el visor WebSocket en vivo piden solo lo nuevo.
- Búsqueda por texto o regex, y envío del texto seleccionado a otras herramientas.
- El HTML se dibuja como en un navegador, sin ejecutarlo.

## Al actualizar

- La app sustituye el contenedor de la versión anterior. Los proyectos se conservan;
  haz una copia de `~/Blackwire/data` antes.
- **Si vienes de la 2.5.0 o anterior**: la API ya solo escucha en este equipo y los
  scripts que la llaman necesitan la cabecera `X-Blackwire-Token`, con el contenido de
  `api-token`, en la carpeta de ajustes de la app.
- En la API, una cabecera repetida es ahora una lista de valores.
- Requiere Docker. El `.dmg` y el `.pkg` son para Apple Silicon y no están firmados;
  los instaladores de Windows tampoco.

Limitaciones conocidas: [`desktop-rs/STATE.md`](https://github.com/Glitchboi-sudo/Blackwire/blob/main/desktop-rs/STATE.md).
