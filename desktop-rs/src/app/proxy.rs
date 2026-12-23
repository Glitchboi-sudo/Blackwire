//! Control del proxy (equivale a `widgets/proxy_control.py`): Start/Stop,
//! configuración persistida en el proyecto y navegador con el CA.

use serde_json::{Value, json};

use super::{AppMsg, BlackwireApp, Dialog};
use crate::api::path_segment;

pub const MODES: [&str; 4] = ["regular", "upstream", "socks5", "transparent"];

#[derive(Debug, Clone, PartialEq)]
pub struct ProxyConfig {
    pub port: u16,
    pub mode: String,
    pub extra: String,
    pub listen_host: String,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            port: 8080,
            mode: "regular".into(),
            extra: String::new(),
            listen_host: String::new(),
        }
    }
}

impl ProxyConfig {
    /// Toma los valores guardados en el config.json del proyecto.
    pub fn seed(&mut self, config: &Value) {
        let port = &config["proxy_port"];
        let port = port.as_u64().or_else(|| port.as_str()?.trim().parse().ok());
        if let Some(p) = port.and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0) {
            self.port = p;
        }
        for (key, slot) in [
            ("proxy_mode", &mut self.mode),
            ("proxy_args", &mut self.extra),
            ("proxy_listen_host", &mut self.listen_host),
        ] {
            if let Some(v) = config[key].as_str() {
                *slot = v.to_string();
            }
        }
    }

    /// Escribe solo las claves del proxy; el resto del config no se toca.
    fn store(&self, config: &mut Value) {
        if !config.is_object() {
            *config = json!({});
        }
        config["proxy_port"] = json!(self.port);
        config["proxy_mode"] = json!(self.mode);
        config["proxy_args"] = json!(self.extra);
        config["proxy_listen_host"] = json!(self.listen_host);
    }

    fn start_path(&self) -> String {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("port", &self.port.to_string())
            .append_pair("mode", &self.mode)
            .append_pair("extra", &self.extra)
            .append_pair("listen_host", &self.listen_host)
            .finish();
        format!("/api/proxy/start?{query}")
    }
}

#[derive(Default)]
pub struct ProxyControl {
    pub config: ProxyConfig,
    /// (etiqueta, dirección) sugeridas por el backend.
    pub interfaces: Vec<(String, String)>,
}

impl ProxyControl {
    pub fn set_interfaces(&mut self, v: &Value) {
        let text = |it: &Value, k: &str| it[k].as_str().unwrap_or_default().to_string();
        self.interfaces = v["interfaces"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|it| (text(it, "label"), text(it, "address")))
            .collect();
    }
}

impl BlackwireApp {
    pub(super) fn proxy_running(&self) -> bool {
        self.proxy_status.as_ref().is_some_and(|p| p.running)
    }

    pub(super) fn toggle_proxy(&mut self) {
        if self.proxy_running() {
            self.status = "Deteniendo proxy…".into();
            self.job(
                |api| {
                    Box::pin(async move {
                        api.post_empty::<Value>("/api/proxy/stop").await
                    })
                },
                |_| AppMsg::ProxyStopped,
            );
        } else {
            let path = self.proxy.config.start_path();
            self.status = format!("Arrancando proxy en :{}…", self.proxy.config.port);
            self.job(
                move |api| Box::pin(async move { api.post_empty(&path).await }),
                AppMsg::ProxyStarted,
            );
        }
    }

    pub(super) fn open_proxy_config(&mut self) {
        self.dialog = Some(Dialog::Proxy(self.proxy.config.clone()));
    }

    /// Guarda la config sobre el config.json actual del proyecto. Se relee
    /// antes de escribir: el PUT reemplaza el archivo entero, y una copia vieja
    /// borraría reglas de scope o de extensiones recién añadidas.
    pub(super) fn save_proxy_config(&mut self, config: ProxyConfig) {
        self.proxy.config = config.clone();
        let running = self.proxy_running();
        self.job(
            move |api| {
                Box::pin(async move {
                    let mut current: Value = api.get("/api/projects/current").await?;
                    let Some(name) = current["project"].as_str().map(path_segment) else {
                        return Ok(Value::Null);
                    };
                    let mut body = current["config"].take();
                    config.store(&mut body);
                    api.put::<Value>(&format!("/api/projects/{name}"), &body).await
                })
            },
            move |_| {
                AppMsg::Notice(
                    if running {
                        "Config guardada. Reinicia el proxy (Stop/Start) para \
                         aplicarla."
                    } else {
                        "Config del proxy guardada"
                    }
                    .into(),
                )
            },
        );
    }

    pub(super) fn open_browser(&mut self) {
        let c = &self.proxy.config;
        let (ok, mut msg) =
            crate::browser::launch_chromium(&c.listen_host, &c.port.to_string());
        if ok && !self.proxy_running() {
            msg.push_str(" — recuerda iniciar el proxy (Start)");
        }
        self.notify(msg);
    }
}

/// Formulario de configuración. Devuelve true al aceptar.
pub fn config_form(
    ui: &mut egui::Ui,
    config: &mut ProxyConfig,
    interfaces: &[(String, String)],
) {
    egui::Grid::new("proxy_config").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Puerto");
        ui.add(egui::DragValue::new(&mut config.port).range(1..=65535).speed(1.0));
        ui.end_row();

        ui.label("Escuchar en");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut config.listen_host)
                    .hint_text("todas las interfaces")
                    .desired_width(150.0),
            );
            egui::ComboBox::from_id_salt("listen").selected_text("Interfaces").show_ui(
                ui,
                |ui| {
                    for (label, address) in interfaces {
                        let on = config.listen_host == *address;
                        if ui.selectable_label(on, label).clicked() {
                            config.listen_host = address.clone();
                        }
                    }
                },
            );
        });
        ui.end_row();

        ui.label("Modo");
        egui::ComboBox::from_id_salt("mode").selected_text(&config.mode).show_ui(
            ui,
            |ui| {
                for m in MODES {
                    ui.selectable_value(&mut config.mode, m.to_string(), m);
                }
            },
        );
        ui.end_row();

        ui.label("Args extra");
        ui.add(
            egui::TextEdit::singleline(&mut config.extra)
                .hint_text("flags extra de mitmdump (ej. upstream:http://…)")
                .desired_width(280.0),
        );
        ui.end_row();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_keeps_the_rest_of_the_project_config() {
        let mut config = json!({"scope_rules": [1], "extensions": {"x": 1}});
        let p = ProxyConfig { port: 9090, ..Default::default() };
        p.store(&mut config);
        assert_eq!(config["scope_rules"], json!([1]));
        assert_eq!(config["extensions"], json!({"x": 1}));
        let mut back = ProxyConfig::default();
        back.seed(&config);
        assert_eq!(back, p);
    }

    #[test]
    fn seed_accepts_text_ports_and_ignores_invalid_ones() {
        let mut p = ProxyConfig::default();
        p.seed(&json!({"proxy_port": "8181"}));
        assert_eq!(p.port, 8181);
        for bad in [json!(0), json!(70000), json!("x"), json!(null)] {
            p.seed(&json!({"proxy_port": bad}));
            assert_eq!(p.port, 8181);
        }
    }

    #[test]
    fn start_query_is_encoded() {
        let p = ProxyConfig { extra: "--set a=b&c #1".into(), ..Default::default() };
        assert_eq!(
            p.start_path(),
            "/api/proxy/start?port=8080&mode=regular\
             &extra=--set+a%3Db%26c+%231&listen_host="
        );
    }
}
