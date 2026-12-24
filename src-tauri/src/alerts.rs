//! Optional local alerts derived from the relay's numeric state, never log prose.
use serde::{Deserialize, Serialize};
use std::time::Duration;
use std::{collections::HashMap, path::PathBuf};
use tokio::time::Instant;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub output_down: bool,
    pub input_stall: bool,
    pub output_back: bool,
    pub sound: bool,
    pub notification: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            output_down: true,
            input_stall: true,
            output_back: false,
            sound: true,
            notification: true,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Alert {
    OutputBack(String),
    OutputDropped(String),
    InputStalled,
    InputDropped,
    Test,
}

impl Alert {
    pub fn copy(&self, language: crate::language::Language) -> (String, &'static str) {
        use crate::language::Language::*;
        match (self, language) {
            (Self::OutputBack(name), English) => {
                (format!("{name} output is back"), "Streaming again.")
            }
            (Self::OutputBack(name), Spanish) => (
                format!("La salida {name} se ha recuperado"),
                "La emisión continúa.",
            ),
            (Self::OutputDropped(name), English) => (
                format!("{name} output dropped"),
                "Mora is retrying this output.",
            ),
            (Self::OutputDropped(name), Spanish) => (
                format!("La salida {name} se ha desconectado"),
                "Mora está intentando reconectarla.",
            ),
            (Self::InputStalled, English) => (
                "OBS stopped sending".into(),
                "No video has arrived for five seconds.",
            ),
            (Self::InputStalled, Spanish) => (
                "OBS ha dejado de enviar vídeo".into(),
                "No se ha recibido vídeo en cinco segundos.",
            ),
            (Self::InputDropped, English) => (
                "OBS stopped sending".into(),
                "The OBS connection dropped during the broadcast.",
            ),
            (Self::InputDropped, Spanish) => (
                "OBS ha dejado de enviar vídeo".into(),
                "Se perdió la conexión con OBS durante la emisión.",
            ),
            (Self::Test, English) => (
                "Mora test alert".into(),
                "A short sound plays with this notification.",
            ),
            (Self::Test, Spanish) => (
                "Alerta de prueba de Mora".into(),
                "Esta notificación incluye un sonido breve.",
            ),
            (Self::OutputBack(name), French) => (
                format!("La sortie {name} est rétablie"),
                "La diffusion a repris.",
            ),
            (Self::OutputBack(name), German) => (
                format!("Ausgabe {name} ist wieder verbunden"),
                "Die Übertragung läuft wieder.",
            ),
            (Self::OutputBack(name), BrazilianPortuguese) => (
                format!("A saída {name} voltou"),
                "A transmissão foi retomada.",
            ),
            (Self::OutputDropped(name), French) => (
                format!("La sortie {name} est déconnectée"),
                "Mora tente de reconnecter cette sortie.",
            ),
            (Self::OutputDropped(name), German) => (
                format!("Ausgabe {name} wurde getrennt"),
                "Mora versucht, diese Ausgabe erneut zu verbinden.",
            ),
            (Self::OutputDropped(name), BrazilianPortuguese) => (
                format!("A saída {name} foi desconectada"),
                "O Mora está tentando reconectar esta saída.",
            ),
            (Self::InputStalled, French) => (
                "OBS ne transmet plus".into(),
                "Aucune vidéo reçue depuis cinq secondes.",
            ),
            (Self::InputStalled, German) => (
                "OBS sendet nicht mehr".into(),
                "Seit fünf Sekunden ist kein Video eingegangen.",
            ),
            (Self::InputStalled, BrazilianPortuguese) => (
                "O OBS parou de enviar vídeo".into(),
                "Nenhum vídeo chegou nos últimos cinco segundos.",
            ),
            (Self::InputDropped, French) => (
                "OBS ne transmet plus".into(),
                "La connexion à OBS a été perdue pendant la diffusion.",
            ),
            (Self::InputDropped, German) => (
                "OBS sendet nicht mehr".into(),
                "Die Verbindung zu OBS wurde während der Übertragung getrennt.",
            ),
            (Self::InputDropped, BrazilianPortuguese) => (
                "O OBS parou de enviar vídeo".into(),
                "A conexão com o OBS caiu durante a transmissão.",
            ),
            (Self::Test, French) => (
                "Notification de test de Mora".into(),
                "Cette notification émet un son bref.",
            ),
            (Self::Test, German) => (
                "Testmeldung von Mora".into(),
                "Bei dieser Meldung ertönt ein kurzer Ton.",
            ),
            (Self::Test, BrazilianPortuguese) => (
                "Alerta de teste do Mora".into(),
                "Esta notificação reproduz um som curto.",
            ),
        }
    }
}

#[derive(Default)]
struct Output {
    live: bool,
    down_since: Option<Instant>,
    alerted: bool,
}
pub struct Manager {
    pub settings: Settings,
    path: Option<PathBuf>,
    outputs: HashMap<String, Output>,
    input_alerted: bool,
    input_missing_since: Option<Instant>,
    last_input_drop_key: Option<(u64, u64)>,
}
impl Manager {
    pub fn new() -> Self {
        Self {
            settings: Settings::default(),
            path: None,
            outputs: HashMap::new(),
            input_alerted: false,
            input_missing_since: None,
            last_input_drop_key: None,
        }
    }
    pub fn load(&mut self, path: PathBuf) {
        self.settings = std::fs::read(&path)
            .ok()
            .filter(|bytes| bytes.len() < 4096)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        self.path = Some(path);
    }
    pub fn set(&mut self, settings: Settings) -> Result<(), String> {
        if let Some(path) = &self.path {
            std::fs::create_dir_all(path.parent().ok_or("Invalid app data location.")?)
                .map_err(|_| "Could not create alerts settings folder.")?;
            let temp = path.with_extension("json.tmp");
            std::fs::write(
                &temp,
                serde_json::to_vec(&settings).map_err(|_| "Could not encode alert settings.")?,
            )
            .map_err(|_| "Could not save alerts settings.")?;
            std::fs::rename(temp, path).map_err(|_| "Could not replace alerts settings.")?;
        }
        self.settings = settings;
        Ok(())
    }
    pub fn observe(
        &mut self,
        now: Instant,
        broadcasting: bool,
        obs_connected: bool,
        ingest_age_ms: Option<u64>,
        targets: &[(String, String, String)],
    ) -> Vec<Alert> {
        if !broadcasting || !obs_connected {
            self.outputs.clear();
            self.input_alerted = false;
            self.input_missing_since = None;
            return vec![];
        }
        let mut result = Vec::new();
        for (id, name, state) in targets {
            let entry = self.outputs.entry(id.clone()).or_default();
            if state == "live" {
                if entry.alerted && self.settings.enabled && self.settings.output_back {
                    result.push(Alert::OutputBack(name.clone()));
                }
                entry.live = true;
                entry.down_since = None;
                entry.alerted = false;
            } else if state == "off" || state == "idle" {
                entry.live = false;
                entry.down_since = None;
                entry.alerted = false;
            } else if entry.live || matches!(state.as_str(), "retrying" | "error" | "down") {
                let since = entry.down_since.get_or_insert(now);
                if now.saturating_duration_since(*since) >= Duration::from_secs(10)
                    && !entry.alerted
                {
                    entry.alerted = true;
                    if self.settings.enabled && self.settings.output_down {
                        result.push(Alert::OutputDropped(name.clone()));
                    }
                }
            }
        }
        self.outputs
            .retain(|id, _| targets.iter().any(|(current, _, _)| current == id));
        let stalled = if let Some(age) = ingest_age_ms {
            self.input_missing_since = None;
            age >= 5_000
        } else {
            now.saturating_duration_since(*self.input_missing_since.get_or_insert(now))
                >= Duration::from_secs(5)
        };
        if stalled && !self.input_alerted {
            self.input_alerted = true;
            if self.settings.enabled && self.settings.input_stall {
                result.push(Alert::InputStalled);
            }
        } else if !stalled {
            self.input_alerted = false;
        }
        result
    }

    pub fn observe_input_drops(&mut self, broadcast_id: u64, sequence: u64) -> Option<Alert> {
        let key = (broadcast_id, sequence);
        if broadcast_id == 0 || sequence == 0 || self.last_input_drop_key == Some(key) {
            return None;
        }
        self.last_input_drop_key = Some(key);
        if self.settings.enabled && self.settings.input_stall {
            Some(Alert::InputDropped)
        } else {
            None
        }
    }
}

// unit: alert timing under an injected clock; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    fn target(state: &str) -> Vec<(String, String, String)> {
        vec![("id".into(), "Output".into(), state.into())]
    }
    #[test]
    fn short_drop_is_quiet_and_retries_coalesce() {
        let epoch = Instant::now();
        let at = |ms| epoch + Duration::from_millis(ms);
        let mut alerts = Manager::new();
        alerts.observe(at(0), true, true, Some(0), &target("live"));
        assert!(alerts
            .observe(at(1), true, true, Some(0), &target("retrying"))
            .is_empty());
        assert!(alerts
            .observe(at(9000), true, true, Some(0), &target("live"))
            .is_empty());
        alerts.observe(at(10000), true, true, Some(0), &target("retrying"));
        assert_eq!(
            alerts
                .observe(at(20000), true, true, Some(0), &target("retrying"))
                .len(),
            1
        );
        assert!(alerts
            .observe(at(30000), true, true, Some(0), &target("retrying"))
            .is_empty());
        assert!(alerts
            .observe(at(31000), true, true, Some(0), &target("live"))
            .is_empty());
    }
    #[test]
    fn tail_and_idle_never_alert_but_a_connected_stall_does() {
        let epoch = Instant::now();
        let at = |ms| epoch + Duration::from_millis(ms);
        let mut alerts = Manager::new();
        alerts.observe(at(0), true, true, Some(0), &target("live"));
        assert!(alerts
            .observe(at(10000), true, false, None, &target("retrying"))
            .is_empty());
        assert!(alerts
            .observe(at(20000), false, false, None, &target("retrying"))
            .is_empty());
        assert_eq!(
            alerts
                .observe(at(30000), true, true, Some(5000), &target("live"))
                .len(),
            1
        );
        assert!(alerts
            .observe(at(31000), true, true, Some(6000), &target("live"))
            .is_empty());
        alerts.observe(at(32000), false, false, None, &[]);
        assert!(alerts
            .observe(at(40000), true, true, None, &target("live"))
            .is_empty());
        assert_eq!(
            alerts
                .observe(at(45000), true, true, None, &target("live"))
                .len(),
            1,
            "an OBS connection with no first video stalls after five seconds"
        );
    }
    #[test]
    fn destination_alert_name_is_scrubbed_before_delivery() {
        let epoch = Instant::now();
        let at = |ms| epoch + Duration::from_millis(ms);
        const SECRET: &str = "SENTINELstreamkey";
        let mut alerts = Manager::new();
        let target = |state: &str| vec![("id".into(), format!("YouTube {SECRET}"), state.into())];
        alerts.observe(at(0), true, true, Some(0), &target("live"));
        alerts.observe(at(1), true, true, Some(0), &target("retrying"));
        let alert = alerts
            .observe(at(10_001), true, true, Some(0), &target("retrying"))
            .remove(0);
        let title = alert.copy(crate::language::Language::Spanish).0;
        assert!(title.contains("se ha desconectado"));
        let delivered = crate::scrub(title, &[SECRET.into()]);
        assert!(!delivered.contains(SECRET));
        assert!(delivered.contains(crate::REDACTED));
    }
    #[test]
    fn dropped_input_alerts_once_and_clean_unpublish_is_quiet() {
        let mut alerts = Manager::new();
        assert!(alerts.observe_input_drops(1, 0).is_none());
        assert!(alerts.observe_input_drops(1, 1).is_some());
        assert!(alerts.observe_input_drops(1, 1).is_none());
        assert!(alerts.observe_input_drops(1, 1).is_none());
        assert!(alerts.observe_input_drops(2, 1).is_some());
    }

    #[test]
    fn a_drop_that_finishes_before_the_health_tick_still_alerts_once() {
        let mut alerts = Manager::new();
        assert!(alerts.observe_input_drops(0, 0).is_none());
        assert!(matches!(
            alerts.observe_input_drops(1, 1),
            Some(Alert::InputDropped)
        ));
        assert!(alerts.observe_input_drops(1, 1).is_none());
        assert!(alerts.observe_input_drops(1, 1).is_none());
        assert!(matches!(
            alerts.observe_input_drops(2, 1),
            Some(Alert::InputDropped)
        ));
        alerts.settings.enabled = false;
        assert!(alerts.observe_input_drops(2, 2).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn output_failure_deadline_uses_monotonic_elapsed_time() {
        let mut alerts = Manager::new();
        alerts.settings.output_back = true;
        alerts.observe(Instant::now(), true, true, Some(0), &target("live"));
        assert!(alerts
            .observe(Instant::now(), true, true, Some(0), &target("retrying"))
            .is_empty());
        tokio::time::advance(std::time::Duration::from_millis(9_999)).await;
        assert!(alerts
            .observe(Instant::now(), true, true, Some(0), &target("retrying"))
            .is_empty());
        tokio::time::advance(std::time::Duration::from_millis(1)).await;
        assert!(
            matches!(alerts.observe(Instant::now(), true, true, Some(0), &target("retrying")).as_slice(),
            [Alert::OutputDropped(name)] if name == "Output")
        );
        assert!(alerts
            .observe(Instant::now(), true, true, Some(0), &target("retrying"))
            .is_empty());
        assert!(
            matches!(alerts.observe(Instant::now(), true, true, Some(0), &target("live")).as_slice(),
            [Alert::OutputBack(name)] if name == "Output")
        );
    }
}
