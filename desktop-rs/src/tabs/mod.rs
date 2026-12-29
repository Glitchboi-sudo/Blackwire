//! Registro de tabs y trait común.

pub mod asset_profile;
pub mod authz;
pub mod chepy;
pub mod collections;
pub mod compare;
pub mod console;
pub mod extensions;
pub mod findings;
pub mod history;
pub mod intercept;
pub mod intruder;
pub mod issues;
pub mod macros;
pub mod match_replace;
pub mod projects;
pub mod repeater;
pub mod scope;
pub mod sensitive;
pub mod webhook_site;
pub mod wiki;

use crate::ctx::{AppCtx, TabAction};
use crate::models::{LogEntry, WsMessage};

pub trait Tab {
    /// Se llama cada frame para TODAS las tabs, visibles o no (trabajo en vivo).
    fn tick(&mut self, _ctx: &AppCtx) {}
    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx);
    /// Broadcast WS (/ws). La app lo llama para TODAS las tabs, no solo la activa.
    fn on_ws(&mut self, _msg: &WsMessage) {}
    /// El stream de logs se (re)conectó: el backend reenvía todo su buffer.
    fn on_console_reset(&mut self) {}
    /// Entrada de log SSE. Solo la consume Console.
    fn on_console_log(&mut self, _entry: &LogEntry) {}
    /// Acción enviada por otra tab (menús "Send to …"). La shell la despacha
    /// solo a la tab destino.
    fn on_action(&mut self, _action: &TabAction) {}
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum TabId {
    Projects,
    Wiki,
    Scope,
    Bypass,
    Proxy,
    History,
    Interceptor,
    Collections,
    Repeater,
    Intruder,
    Cipher,
    Compare,
    Sensitive,
    Extensions,
    Console,
    Macros,
    AssetProfile,
    Session,
    MatchReplace,
    WebhookSite,
    Authz,
    Findings,
    Issues,
    /// Sub-página de Proxy.
    WebSocket,
}

impl TabId {
    pub const ALL: &[TabId] = &[
        TabId::Projects,
        TabId::Wiki,
        TabId::Scope,
        TabId::Bypass,
        TabId::Proxy,
        TabId::History,
        TabId::Interceptor,
        TabId::Collections,
        TabId::Repeater,
        TabId::Intruder,
        TabId::Cipher,
        TabId::Compare,
        TabId::Sensitive,
        TabId::Extensions,
        TabId::Console,
        TabId::Macros,
        TabId::AssetProfile,
        TabId::Session,
        TabId::MatchReplace,
        TabId::WebhookSite,
        TabId::Authz,
        TabId::Findings,
        TabId::Issues,
        TabId::WebSocket,
    ];

    /// Identificador estable (ajustes y `BLACKWIRE_START_TAB`).
    pub fn key(self) -> &'static str {
        match self {
            TabId::Projects => "projects",
            TabId::Wiki => "wiki",
            TabId::Scope => "scope",
            TabId::Bypass => "bypass",
            TabId::Proxy => "proxy",
            TabId::History => "history",
            TabId::Interceptor => "interceptor",
            TabId::Collections => "collections",
            TabId::Repeater => "repeater",
            TabId::Intruder => "intruder",
            TabId::Cipher => "cipher",
            TabId::Compare => "compare",
            TabId::Sensitive => "sensitive",
            TabId::Extensions => "extensions",
            TabId::Console => "console",
            TabId::Macros => "macros",
            TabId::AssetProfile => "asset_profile",
            TabId::Session => "session",
            TabId::MatchReplace => "match_replace",
            TabId::WebhookSite => "webhook_site",
            TabId::Authz => "authz",
            TabId::Findings => "findings",
            TabId::Issues => "issues",
            TabId::WebSocket => "websocket",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.key() == key)
    }

    pub fn title(self) -> &'static str {
        match self {
            TabId::Projects => "Projects",
            TabId::Wiki => "Wiki",
            TabId::Scope => "Scope",
            TabId::Bypass => "Proxy Bypass",
            TabId::Proxy => "Proxy",
            TabId::History => "History",
            TabId::Interceptor => "Interceptor",
            TabId::Collections => "Collections",
            TabId::Repeater => "Repeater",
            TabId::Intruder => "Intruder",
            TabId::Cipher => "Decoder",
            TabId::Compare => "Comparer",
            TabId::Sensitive => "Sensitive",
            TabId::Extensions => "Extensions",
            TabId::Console => "Console",
            TabId::Macros => "Macros",
            TabId::AssetProfile => "Asset Profile",
            TabId::Session => "Session",
            TabId::MatchReplace => "Match && Replace",
            TabId::WebhookSite => "Webhook.site",
            TabId::Authz => "Authorization",
            TabId::Findings => "Findings",
            TabId::Issues => "Issues",
            TabId::WebSocket => "WebSocket",
        }
    }

    /// Projects y Wiki siempre visibles; el resto requiere proyecto activo
    /// (igual que la GUI web).
    pub fn requires_project(self) -> bool {
        !matches!(self, TabId::Projects | TabId::Wiki)
    }
}

/// Contenedor de todas las tabs; la shell lo instancia una vez.
pub struct Tabs {
    pub projects: projects::ProjectsTab,
    pub wiki: wiki::WikiTab,
    pub scope: scope::ScopeTab,
    pub history: history::HistoryTab,
    pub intercept: intercept::InterceptTab,
    pub collections: collections::CollectionsTab,
    pub repeater: repeater::RepeaterTab,
    pub intruder: intruder::IntruderTab,
    pub chepy: chepy::ChepyTab,
    pub compare: compare::CompareTab,
    pub sensitive: sensitive::SensitiveTab,
    pub extensions: extensions::ExtensionsTab,
    pub console: console::ConsoleTab,
    pub macros: macros::MacrosTab,
    pub asset_profile: asset_profile::AssetProfileTab,
    pub match_replace: match_replace::MatchReplaceTab,
    pub webhook_site: webhook_site::WebhookSiteTab,
    pub authz: authz::AuthzTab,
    pub findings: findings::FindingsTab,
    pub issues: issues::IssuesTab,
}

impl Tabs {
    pub fn new() -> Self {
        Self {
            projects: projects::ProjectsTab::new(),
            wiki: wiki::WikiTab::new(),
            scope: scope::ScopeTab::new(),
            history: history::HistoryTab::new(),
            intercept: intercept::InterceptTab::new(),
            collections: collections::CollectionsTab::new(),
            repeater: repeater::RepeaterTab::new(),
            intruder: intruder::IntruderTab::new(),
            chepy: chepy::ChepyTab::new(),
            compare: compare::CompareTab::new(),
            sensitive: sensitive::SensitiveTab::new(),
            extensions: extensions::ExtensionsTab::new(),
            console: console::ConsoleTab::new(),
            macros: macros::MacrosTab::new(),
            asset_profile: asset_profile::AssetProfileTab::new(),
            match_replace: match_replace::MatchReplaceTab::new(),
            webhook_site: webhook_site::WebhookSiteTab::new(),
            authz: authz::AuthzTab::new(),
            findings: findings::FindingsTab::new(),
            issues: issues::IssuesTab::new(),
        }
    }

    pub fn get(&mut self, id: TabId) -> &mut dyn Tab {
        match id {
            TabId::Projects => &mut self.projects,
            TabId::Wiki => &mut self.wiki,
            TabId::Scope | TabId::Bypass => &mut self.scope,
            TabId::Proxy | TabId::History | TabId::WebSocket => &mut self.history,
            TabId::Interceptor => &mut self.intercept,
            TabId::Collections | TabId::Session => &mut self.collections,
            TabId::Repeater => &mut self.repeater,
            TabId::Intruder => &mut self.intruder,
            TabId::Cipher => &mut self.chepy,
            TabId::Compare => &mut self.compare,
            TabId::Sensitive => &mut self.sensitive,
            TabId::Extensions => &mut self.extensions,
            TabId::Console => &mut self.console,
            TabId::Macros => &mut self.macros,
            TabId::AssetProfile => &mut self.asset_profile,
            TabId::MatchReplace => &mut self.match_replace,
            TabId::WebhookSite => &mut self.webhook_site,
            TabId::Authz => &mut self.authz,
            TabId::Findings => &mut self.findings,
            TabId::Issues => &mut self.issues,
        }
    }

    /// Visita cada tab una sola vez (varios `TabId` comparten la misma).
    pub fn for_each(&mut self, mut f: impl FnMut(&mut dyn Tab)) {
        let tabs: [&mut dyn Tab; 20] = [
            &mut self.projects,
            &mut self.wiki,
            &mut self.scope,
            &mut self.history,
            &mut self.intercept,
            &mut self.collections,
            &mut self.repeater,
            &mut self.intruder,
            &mut self.chepy,
            &mut self.compare,
            &mut self.sensitive,
            &mut self.extensions,
            &mut self.console,
            &mut self.macros,
            &mut self.asset_profile,
            &mut self.match_replace,
            &mut self.webhook_site,
            &mut self.authz,
            &mut self.findings,
            &mut self.issues,
        ];
        for tab in tabs {
            f(tab);
        }
    }
}
