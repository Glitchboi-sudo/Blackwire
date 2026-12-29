Blackwire se queda con lo imprescindible y el resto pasa a **addons**, que se instalan con
un clic desde un catálogo aparte:
[Blackwire-Addons](https://github.com/Glitchboi-sudo/Blackwire-Addons).

## Nuevo

- **Catálogo**: busca addons, lee su código, instálalos y actualízalos desde la app. Se
  comprueba el sha256 de cada archivo.
- **Addons más fáciles de escribir**: una carpeta con funciones sueltas, como
  `on_request(flow, cfg)`. *Nuevo…* crea un ejemplo listo para publicar.
- **Se integran en la interfaz**: formularios con tablas y campos condicionales, y acciones
  en el clic derecho del historial, que muestran un texto o abren el Repeater.
- **Actúan en todo lo que envías**: también en Repeater, Intruder, Collections y Macros.
- **Issues**: página nueva con los avisos de los addons, sin repetir. Pasan a hallazgo con un
  clic.
- **Tareas largas**: con progreso, registro y botón para detenerlas.
- **Programas de tu equipo**: un addon puede proponer sqlmap, nuclei u otro. Siempre ves el
  comando y lo aceptas antes.
- **Recarga en caliente**: los cambios se aplican al guardar, sin reiniciar el proxy.
- **Depurar**: registro, errores con su línea, tiempos y prueba con un request del historial
  sin enviar nada.

## Cambia

- **Headers Injector** y **Rate Limiter** ya no vienen incluidos: están en el catálogo. Las
  copias que tengas siguen funcionando hasta que instales la versión nueva, que conserva la
  configuración. Rate Limiter ya no detiene todo el proxy mientras espera.
- **Match & Replace** es parte de la herramienta, y conserva por separado las cabeceras
  repetidas, como `Set-Cookie`.
- Tus extensiones `.py` siguen funcionando sin cambios.

## Al actualizar

- La app sustituye el contenedor de la versión anterior. Los proyectos se conservan; haz una
  copia de `~/Blackwire/data` antes.
- **Un addon es código que ve todo tu tráfico.** El catálogo garantiza que recibes lo que se
  publicó, no que sea de fiar: lee el código antes de instalarlo.
- **Si vienes de la 2.5.0 o anterior**: la API solo escucha en este equipo y pide la cabecera
  `X-Blackwire-Token`, con el contenido de `api-token`, en la carpeta de ajustes de la app.
- Requiere Docker. El `.dmg` y el `.pkg` son para Apple Silicon y no están firmados; los
  instaladores de Windows tampoco.

Limitaciones conocidas: [`desktop-rs/STATE.md`](https://github.com/Glitchboi-sudo/Blackwire/blob/main/desktop-rs/STATE.md).
