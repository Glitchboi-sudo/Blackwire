//! Análisis de las respuestas de un ataque: patrones que coinciden, valores
//! extraídos y resultados que se salen de lo normal.

use std::sync::Arc;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use super::intruder::IntruderResult;
use crate::models::SendRawResponse;
use crate::rawhttp;

/// Con menos resultados no hay un «normal» con el que comparar.
const MIN_ROWS: usize = 5;
/// Un valor extraído más largo no cabe en la tabla ni ayuda.
const MAX_EXTRACT: usize = 300;

/// Patrones del formulario, uno por línea. Se guardan con el ataque.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GrepConfig {
    pub matches: String,
    pub extracts: String,
}

/// Lo que se calcula de cada respuesta, una sola vez.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Analysis {
    pub matches: Vec<bool>,
    pub extracts: Vec<String>,
    /// Longitud sin contar las veces que la respuesta repite el payload.
    pub net_length: i64,
}

pub struct Grep {
    matches: Vec<Regex>,
    extracts: Vec<Regex>,
}

/// Líneas con contenido: los títulos de las columnas.
pub fn patterns(text: &str) -> Vec<&str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).collect()
}

/// Regex sin distinguir mayúsculas; si no es válida, se busca tal cual.
fn compile(text: &str) -> Vec<Regex> {
    let build = |p: &str| RegexBuilder::new(p).case_insensitive(true).build();
    patterns(text)
        .into_iter()
        .filter_map(|p| build(p).or_else(|_| build(&regex::escape(p))).ok())
        .collect()
}

impl Grep {
    pub fn new(config: &GrepConfig) -> Self {
        Self { matches: compile(&config.matches), extracts: compile(&config.extracts) }
    }

    pub fn analyze(
        &self,
        payload: &str,
        length: i64,
        r: &SendRawResponse,
    ) -> Analysis {
        let body = r.body.as_deref().unwrap_or_default();
        let reflected = match payload.len() {
            // Uno muy corto aparece por casualidad en cualquier página.
            0..4 => 0,
            n => body.matches(payload).count() * n,
        };
        let net_length = length - i64::try_from(reflected).unwrap_or(0);
        if self.matches.is_empty() && self.extracts.is_empty() {
            return Analysis { net_length, ..Default::default() };
        }
        let text = format!("{}\n\n{body}", rawhttp::headers_to_lines(&r.headers));
        let extract = |re: &Regex| {
            let found = re.captures(&text).and_then(|c| c.get(1).or_else(|| c.get(0)));
            let value = found.map_or("", |m| m.as_str());
            value.chars().take(MAX_EXTRACT).collect()
        };
        Analysis {
            matches: self.matches.iter().map(|re| re.is_match(&text)).collect(),
            extracts: self.extracts.iter().map(extract).collect(),
            net_length,
        }
    }

    /// Analiza de nuevo resultados ya recibidos.
    pub fn analyze_all(&self, rows: &[Arc<IntruderResult>]) -> Vec<Analysis> {
        rows.iter().map(|r| self.analyze(&r.payload, r.length, &r.response)).collect()
    }
}

/// Mediana y desviación absoluta mediana.
fn spread(mut values: Vec<i64>) -> (i64, i64) {
    let median = |v: &mut Vec<i64>| {
        let mid = v.len() / 2;
        *v.select_nth_unstable(mid).1
    };
    let center = median(&mut values);
    let mut away: Vec<i64> = values.iter().map(|v| (v - center).abs()).collect();
    (center, median(&mut away))
}

/// ¿Es un caso raro? Hasta el 5 % de los resultados, y siempre minoría clara.
fn rare(count: usize, total: usize) -> bool {
    count <= (total / 20).max(1)
}

/// Motivo por el que cada resultado llama la atención, si lo hace. Compara con el
/// resto del ataque: estado poco frecuente, longitud o tiempo fuera de lo normal y
/// patrones que casi nadie cumple.
pub fn anomalies(
    rows: &[Arc<IntruderResult>],
    analysis: &[Analysis],
    patterns: &[&str],
) -> Vec<Option<String>> {
    let total = rows.len().min(analysis.len());
    let mut reasons: Vec<Vec<String>> = vec![Vec::new(); rows.len()];
    if total < MIN_ROWS {
        return vec![None; rows.len()];
    }
    let mut groups: std::collections::BTreeMap<i64, Vec<usize>> = Default::default();
    for (i, r) in rows[..total].iter().enumerate() {
        groups.entry(r.status).or_default().push(i);
    }
    for (status, members) in &groups {
        if rare(members.len(), total) {
            let text = match status {
                0 => "sin respuesta".to_string(),
                s => format!("estado {s}"),
            };
            members.iter().for_each(|&i| reasons[i].push(text.clone()));
        }
        if members.len() < MIN_ROWS || *status == 0 {
            continue;
        }
        let (center, mad) =
            spread(members.iter().map(|&i| analysis[i].net_length).collect());
        let limit = (mad * 8).max(center / 100).max(8);
        let odd: Vec<usize> = members
            .iter()
            .copied()
            .filter(|&i| (analysis[i].net_length - center).abs() > limit)
            .collect();
        // Si son muchos, la longitud varía de por sí y no dice nada.
        if odd.len() <= (members.len() / 10).max(1) {
            for i in odd {
                let away = analysis[i].net_length - center;
                reasons[i].push(format!("longitud {away:+}"));
            }
        }
    }
    let (center, mad) = spread(rows[..total].iter().map(|r| r.time).collect());
    let limit = center + (mad * 10).max(1000);
    for (i, r) in rows[..total].iter().enumerate() {
        if r.time > limit {
            reasons[i].push(format!("lento {} ms", r.time));
        }
    }
    for (n, pattern) in patterns.iter().enumerate() {
        let hit = |i: &usize| analysis[*i].matches.get(n) == Some(&true);
        let hits: Vec<usize> = (0..total).filter(hit).collect();
        if rare(hits.len(), total) {
            hits.iter().for_each(|&i| reasons[i].push(format!("coincide «{pattern}»")));
        }
    }
    reasons.into_iter().map(|r| Some(r.join(" · ")).filter(|r| !r.is_empty())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(payload: &str, status: i64, time: i64, body: &str) -> Arc<IntruderResult> {
        Arc::new(IntruderResult {
            payload: payload.into(),
            status,
            time,
            length: body.len() as i64,
            response: SendRawResponse {
                headers: json!({"Set-Cookie": ["a=1", "b=22"]}),
                body: Some(body.into()),
                ..Default::default()
            },
            ..Default::default()
        })
    }

    fn grep(matches: &str, extracts: &str) -> Grep {
        Grep::new(&GrepConfig { matches: matches.into(), extracts: extracts.into() })
    }

    #[test]
    fn matches_and_extracts() {
        let g = grep("ERROR\n\n sql (syntax\nset-cookie: b", r#""id":(\d+)"#);
        let r = row("x", 200, 1, r#"Sql (Syntax {"id":42}"#);
        let a = g.analyze("x", 21, &r.response);
        // La segunda no es una regex válida: se busca como texto.
        assert_eq!(a.matches, [false, true, true]);
        assert_eq!(a.extracts, ["42"]);
        let whole = grep("", r"id..\d").analyze("x", 21, &r.response);
        assert_eq!(whole.extracts, [r#"id":4"#]);
        assert_eq!(grep("", "nope").analyze("x", 1, &r.response).extracts, [""]);
    }

    fn reasons(rows: &[Arc<IntruderResult>], g: &Grep, p: &[&str]) -> Vec<String> {
        let found = anomalies(rows, &g.analyze_all(rows), p);
        found.into_iter().map(Option::unwrap_or_default).collect()
    }

    #[test]
    fn odd_results_stand_out() {
        let mut rows: Vec<_> =
            (0..40).map(|i| row(&format!("pay{i:03}"), 200, 20 + i % 5, "same page")).collect();
        rows[3] = row("admin", 302, 20, "");
        rows[7] = row("' or 1=1", 200, 20, "same page plus everything else in the table");
        rows[9] = row("sleep", 200, 5200, "same page");
        rows[11] = row("quote", 200, 20, "same pagX");
        let found = reasons(&rows, &grep("pagx", ""), &["pagx"]);
        assert_eq!(found[3], "estado 302");
        assert_eq!(found[7], "longitud +34");
        assert_eq!(found[9], "lento 5200 ms");
        assert_eq!(found[11], "coincide «pagx»");
        assert_eq!(found.iter().filter(|r| !r.is_empty()).count(), 4);
    }

    /// Una página que repite el payload no es anómala por ser más larga.
    #[test]
    fn reflected_payloads_are_not_anomalies() {
        let rows: Vec<_> = (1..30)
            .map(|i| {
                let p = "a".repeat(if i == 9 { 400 } else { 10 });
                row(&p, 200, 5, &format!("You searched: {p}."))
            })
            .collect();
        assert!(reasons(&rows, &grep("", ""), &[]).iter().all(String::is_empty));
    }

    #[test]
    fn noise_and_small_attacks_are_quiet() {
        let few = [row("a", 200, 1, "x"), row("b", 500, 1, "y")];
        assert!(reasons(&few, &grep("", ""), &[]).iter().all(String::is_empty));
        // Longitudes que varían siempre, y estados repartidos.
        let rows: Vec<_> = (0..60)
            .map(|i| row("p", [200, 404][i % 2], 9, &"z".repeat(i * 37 % 900)))
            .collect();
        assert!(reasons(&rows, &grep("", ""), &[]).iter().all(String::is_empty));
    }

    #[test]
    fn half_received_analysis_is_safe() {
        let rows: Vec<_> = (0..9).map(|_| row("a", 200, 1, "x")).collect();
        let done = grep("", "").analyze_all(&rows[..6]);
        assert_eq!(anomalies(&rows, &done, &[]).len(), 9);
    }
}
