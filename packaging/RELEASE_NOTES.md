La app de escritorio pasa a ser un binario nativo en Rust: ya no necesita Python
ni Qt. La API del backend y los proyectos existentes no cambian.

## Corregido en el proxy

- **Intercept ya no congela el proxy.** Con una petición pausada, las siguientes no
  llegaban a la cola y acababan guardadas como error 502 sin body.
- Una captura ya no se pierde si la base de datos está ocupada o si la respuesta
  trae un `Content-Encoding` corrupto.
- Las peticiones fallidas conservan su body y su scope.
- Vaciar el body en Intercept tiene efecto.

## App de escritorio

- Las mismas herramientas que la versión 2.1.1, con el servidor MCP en el mismo
  binario (`blackwire-desktop --mcp`).
- Cada versión usa su propia imagen del backend, así que actualizar la app también
  actualiza el backend.

## Al actualizar

- Si el backend anterior sigue en marcha, cierra la app nueva y vuelve a abrirla para
  que arranque el actualizado.
- Requiere Docker. El `.dmg` y el `.pkg` son para Apple Silicon y no están firmados;
  los instaladores de Windows tampoco.

Limitaciones conocidas: [`desktop-rs/STATE.md`](https://github.com/Glitchboi-sudo/Blackwire/blob/main/desktop-rs/STATE.md).
