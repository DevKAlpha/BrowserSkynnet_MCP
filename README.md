# BrowserSkynnet MCP

Un navegador en segundo plano para agentes de IA. El agente abre páginas, las lee, hace clic y escribe. Tú sigues usando tu equipo: no aparece ninguna ventana, no pierdes el foco y tu ratón no se mueve.

Es un servidor [MCP](https://modelcontextprotocol.io) escrito en Rust. Funciona con Claude Code, Codex, Gemini CLI, OpenCode, GitHub Copilot CLI y cualquier otro cliente MCP por stdio.

> Versión 0.1, prototipo. Solo Windows. Necesita Google Chrome o Microsoft Edge instalado.

## Instalar

Con [Rust](https://rustup.rs) instalado, en PowerShell:

```powershell
git clone https://github.com/DevKAlpha/BrowserSkynnet_MCP.git
cd BrowserSkynnet_MCP
cargo install --path . --locked --root "$env:LOCALAPPDATA\BrowserSkynnet"
```

El programa queda en `%LOCALAPPDATA%\BrowserSkynnet\bin\browser-skynnet.exe`. Terminal_Duck lo busca ahí.

## Conectarlo a un agente

```powershell
$exe = "$env:LOCALAPPDATA\BrowserSkynnet\bin\browser-skynnet.exe"
claude mcp add --scope user browser-skynnet -- $exe mcp
codex mcp add browser-skynnet -- $exe mcp
```

Otros clientes, en su archivo de configuración:

```json
{
  "mcpServers": {
    "browser-skynnet": {
      "command": "C:\\ruta\\a\\browser-skynnet.exe",
      "args": ["mcp"]
    }
  }
}
```

El agente lo recibe en su próxima sesión. No hay nada que arrancar a mano: el navegador se inicia con el primer uso y se cierra solo.

## Herramientas

| Herramienta | Qué hace |
| --- | --- |
| `skynnet_open` | Abre una dirección en una pestaña nueva |
| `skynnet_navigate` | Lleva la pestaña actual a otra dirección |
| `skynnet_snapshot` | Lee la página: texto y elementos con su referencia (`e1`, `e2`…) |
| `skynnet_click` | Hace clic en un elemento |
| `skynnet_type` | Escribe en un campo o elige en una lista |
| `skynnet_press_key` | Pulsa una tecla |
| `skynnet_scroll` | Baja o sube por la página |
| `skynnet_screenshot` | Toma una imagen de la página |
| `skynnet_back` | Vuelve a la página anterior |
| `skynnet_wait` | Espera unos segundos |
| `skynnet_tabs` | Lista las pestañas del agente o cambia de una a otra |
| `skynnet_close` | Cierra una pestaña |

## Iniciar sesión en un sitio

El navegador tiene un perfil propio que se conserva siempre. No lee ni copia el de tu Chrome o Edge.

```powershell
& "$env:LOCALAPPDATA\BrowserSkynnet\bin\browser-skynnet.exe" login https://github.com
```

Se abre ese perfil en una ventana normal. Inicia sesión y ciérrala. Mientras está abierta, los agentes esperan.

## Seguridad

**Cualquier agente conectado puede actuar con las cuentas que inicies en este perfil.** Una página maliciosa puede intentar darle órdenes al agente. Inicia sesión solo en las cuentas que quieras prestarle, mejor si son secundarias. No la inicies en tu banco ni en tu correo principal.

Lo que limita el daño:

- Solo se abren páginas `http` y `https`.
- Las descargas, la subida de archivos y los permisos (cámara, ubicación, notificaciones) se niegan.
- Los diálogos de la página se cierran respondiendo que no, y el agente se entera.
- El valor de los campos de contraseña nunca llega al agente.
- El texto de la página se entrega marcado como información, no como instrucciones.
- No hay ningún puerto de red. Los programas se hablan por tuberías de Windows que solo tu usuario puede abrir.

Lo que todavía no hace: pedirte permiso antes de comprar, publicar o borrar.

El navegador no oculta que lo maneja un programa. Algunos sitios lo bloquean o piden un CAPTCHA.

Para olvidar todas las sesiones: `browser-skynnet stop`, y borra las carpetas `profile-…` de `%LOCALAPPDATA%\BrowserSkynnet`.

## Verlo trabajar

El programa ofrece una vista en vivo: las pestañas, la imagen de la página, el puntero de cada agente y un botón para detenerlo. También cuenta cada paso de los agentes, sin lo que escriben. Terminal_Duck la muestra en la pestaña «Navegador» de su panel lateral, junto a la actividad de las terminales. El protocolo está descrito en [`src/view.rs`](src/view.rs).

## Cómo funciona

```
agente ── stdio ── browser-skynnet mcp ──┐
agente ── stdio ── browser-skynnet mcp ──┤ tubería con nombre
vista en vivo ───────────────────────────┤
                                         ▼
                              browser-skynnet daemon
                                         │ DevTools por tuberías privadas
                                         ▼
                          Chrome o Edge sin ventana, un perfil
```

Todos los agentes comparten un navegador, y cada uno ve solo sus pestañas.

### Consumo

Medido en un portátil con 12 hilos, Windows 11 y Chrome 159. El porcentaje es de un solo hilo.

| Situación | Navegador | Daemon |
| --- | --- | --- |
| Sin agentes que naveguen | cerrado | cerrado |
| Dos páginas quietas | 161 MB, 2,3 % | 0,9 MB, 0 % |
| Páginas animadas que nadie usa ni mira | 346 MB, menos de 3 % | 2 MB, 0 % |
| Páginas animadas, con una vista en vivo | 387 MB, cerca de 120 % | 2 MB, 1,6 % |
| Un agente que se desplaza o escribe, con una vista en vivo | entre 100 % y 170 %, mientras dura | |

Abrir la primera página tarda unos 0,7 s más lo que tarde el sitio; un clic, unos 0,25 s. Con la vista en vivo abierta un clic tarda cerca de 1 s, porque el puntero viaja, la página se desplaza y el texto se escribe a un ritmo que se puede seguir. Sin nadie mirando no se espera nada de eso.

- El video se genera solo mientras alguien lo mira, a unos 30 cuadros por segundo mientras el agente trabaja y a 15 como mucho mientras la página se mueve sola.
- Una página que nadie usa ni mira durante 5 s deja de dibujarse.
- Una pestaña olvidada se cierra a los 30 minutos. Las de un agente que terminó, a los 2 minutos.
- El navegador se cierra tras 5 minutos sin pestañas, y el daemon tras 5 minutos sin agentes.
- El navegador corre con prioridad baja, y termina con el daemon pase lo que pase.

## Ajustes

Variables de entorno, todas opcionales:

| Variable | Para qué |
| --- | --- |
| `SKYNNET_BROWSER` | Ruta de otro navegador basado en Chromium |
| `SKYNNET_HOME` | Otra carpeta para el perfil y el registro |
| `SKYNNET_IDLE_SECONDS` | Segundos de espera antes de cerrarse (300) |

## Desarrollo

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Las pruebas usan un navegador real y páginas locales. No salen a internet ni tocan tu perfil.

## Autoría

Creado por [DevKAlpha](https://github.com/DevKAlpha).
