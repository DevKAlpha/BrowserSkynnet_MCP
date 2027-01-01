//! `browser-skynnet`: see the documentation of the library.

const HELP: &str = "\
BrowserSkynnet: un navegador en segundo plano para agentes de IA (MCP)

Uso: browser-skynnet <orden>

  mcp               Servidor MCP por stdio. Lo inicia el agente.
  login [dirección] Abre el perfil en una ventana para iniciar sesión.
  status            Dice si está en marcha, y con cuántas pestañas.
  stop              Cierra el navegador y el programa que lo maneja.
  update            Instala la última versión. Con --check solo dice si la hay.
  --version         Dice la versión.

Para conectarlo a un agente:
  claude mcp add --scope user browser-skynnet -- <ruta>\\browser-skynnet.exe mcp
  codex mcp add browser-skynnet -- <ruta>\\browser-skynnet.exe mcp";

#[cfg(windows)]
fn main() {
    use browser_skynnet::{daemon, login, relay, update};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.first().map(String::as_str) {
        Some("mcp") => std::process::exit(relay::run()),
        Some("daemon") => std::process::exit(daemon::run()),
        Some("login") => login::login(args.get(1).map(String::as_str)),
        Some("status") => login::status(),
        Some("stop") => login::stop(),
        Some("update") if args.get(1).is_some_and(|arg| arg == "--check") => update::check_only(),
        Some("update") => update::update(),
        Some("--version" | "-V") => {
            println!("browser-skynnet {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help" | "-h" | "help") | None => {
            println!("{HELP}");
            Ok(())
        }
        Some(other) => Err(format!("no existe la orden «{other}»\n\n{HELP}")),
    };
    if let Err(problem) = done {
        eprintln!("Error: {problem}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("{HELP}\n\nPor ahora funciona solo en Windows.");
    std::process::exit(1);
}
