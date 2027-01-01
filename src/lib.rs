//! A web browser AI agents drive in the background.
//!
//! Each agent starts `browser-skynnet mcp`, a small program that speaks the
//! Model Context Protocol over stdio (`mcp`, `relay`). The first time an
//! agent uses a tool, that program starts the daemon, or joins the one that
//! runs already, through a named pipe only this user can open (`link`).
//!
//! The daemon (`daemon`) runs one Chrome or Edge without a window (`chrome`),
//! drives it with the DevTools protocol over two private pipes (`cdp`), and
//! gives each agent its own tabs (`engine`). Nothing goes through the
//! mouse, the keyboard or the focus of the user. Whoever wants to watch, such
//! as Terminal_Duck, asks for the live view (`view`): only then is there
//! video.
//!
//! New versions come from the releases on GitHub (`update`, `web`).

pub mod address;
pub mod mcp;
pub mod page;

#[cfg(windows)]
pub mod cdp;
#[cfg(windows)]
pub mod chrome;
#[cfg(windows)]
pub mod daemon;
#[cfg(windows)]
pub mod engine;
#[cfg(windows)]
pub mod link;
#[cfg(windows)]
pub mod login;
#[cfg(windows)]
pub mod place;
#[cfg(windows)]
pub mod relay;
#[cfg(windows)]
pub mod update;
#[cfg(windows)]
pub mod view;
#[cfg(windows)]
pub mod web;

/// The name the browser has among an agent's MCP servers.
pub const SERVER_NAME: &str = "browser-skynnet";
