//! What the user runs by hand: signing in to sites, and seeing or stopping
//! the daemon.

use std::time::Duration;

use serde_json::Value;

use crate::address;
use crate::chrome;
use crate::link::{self, Link, VERSION};
use crate::place::Place;
use crate::update;

fn wait<T>(work: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(work)
}

async fn answer<S>(link: &mut Link<S>) -> Option<Value>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite,
{
    let line = link::read_line(&mut link.reader).await?;
    serde_json::from_str(&line).ok()
}

/// Opens the profile of the browser in a window, at `address`, and waits
/// for the user to close it. The agents wait meanwhile.
pub fn login(address: Option<&str>) -> Result<(), String> {
    let address = match address {
        Some(text) => address::web_address(text)
            .ok_or_else(|| format!("«{text}» no es una dirección web"))?
            .to_string(),
        None => address::BLANK.to_owned(),
    };
    let place = Place::find()?;
    let browser = chrome::find()?;
    wait(async {
        let mut link = link::reach(&place, "pause", "").await?;
        if answer(&mut link).await.is_none() {
            return Err("el navegador no se pudo detener".to_owned());
        }
        let window = chrome::start_window(&browser, &place.profile(browser.name), &address)?;
        println!("Inicia sesión en los sitios que quieras y cierra la ventana al terminar.");
        println!("Los agentes esperan mientras tanto.");
        tokio::task::spawn_blocking(move || window.wait(Duration::MAX))
            .await
            .map_err(|error| error.to_string())?;
        println!("Listo: el navegador en segundo plano usa ahora esas sesiones.");
        // The link closes here, and the agents go on.
        drop(link);
        Ok(())
    })
}

/// Says how the daemon is doing, and if there is a new version.
pub fn status() -> Result<(), String> {
    let place = Place::find()?;
    let said = wait(async {
        let Some(mut link) = link::connect(&place, "status", "").await? else {
            println!(
                "BrowserSkynnet {VERSION} no está en marcha. Arranca solo cuando un agente lo usa."
            );
            return Ok(());
        };
        let status = answer(&mut link).await.ok_or("no respondió")?;
        println!(
            "BrowserSkynnet {} en marcha",
            status["version"].as_str().unwrap_or(VERSION)
        );
        println!("  Proceso:    {}", status["process"]);
        match status["browser"].as_object() {
            Some(browser) => println!(
                "  Navegador:  {} (proceso {})",
                browser["name"].as_str().unwrap_or_default(),
                browser["process"]
            ),
            None => println!("  Navegador:  cerrado hasta que haga falta"),
        }
        println!("  Agentes:    {}", status["agents"]);
        println!("  Pestañas:   {}", status["tabs"]);
        println!(
            "  Datos:      {}",
            status["home"].as_str().unwrap_or_default()
        );
        Ok(())
    });
    update::mention();
    said
}

/// Ends the daemon and its browser.
pub fn stop() -> Result<(), String> {
    let place = Place::find()?;
    wait(async {
        let Some(mut link) = link::connect(&place, "stop", "").await? else {
            println!("BrowserSkynnet no estaba en marcha.");
            return Ok(());
        };
        // It answers, and hangs up once the browser saved its profile.
        while answer(&mut link).await.is_some() {}
        println!("BrowserSkynnet se detuvo.");
        Ok(())
    })
}
