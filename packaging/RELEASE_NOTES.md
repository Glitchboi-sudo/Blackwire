Versión de seguridad y rendimiento. Se recomienda actualizar: hasta la 2.5.0 la API
quedaba accesible desde la red, sin autenticación.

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

## Mejoras

- Lo que envían Repeater, Intruder, Collections, Macros y MCP queda en el historial con
  su origen (`source:repeater`), incluido cada salto de un redirect.
- Columnas de tipo, tamaño, duración y origen; etiquetas y notas por request, con las
  teclas `S`, `T` y `N` y los filtros `tag:` y `note:`.
- El historial y el visor WebSocket en vivo piden solo lo nuevo.
- Búsqueda por texto o regex, y envío del texto seleccionado a otras herramientas.
- El HTML se dibuja como en un navegador, sin ejecutarlo.

## Al actualizar

- La app sustituye el contenedor de la versión anterior. Los proyectos se conservan.
- **Los scripts que llaman a la API necesitan el token**: cabecera `X-Blackwire-Token`
  con el contenido de `api-token`, en la carpeta de ajustes de la app.
- Requiere Docker. El `.dmg` y el `.pkg` son para Apple Silicon y no están firmados;
  los instaladores de Windows tampoco.

Limitaciones conocidas: [`desktop-rs/STATE.md`](https://github.com/Glitchboi-sudo/Blackwire/blob/main/desktop-rs/STATE.md).
