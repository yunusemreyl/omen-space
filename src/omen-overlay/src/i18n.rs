use omen_types::i18n::{detect_env_lang, parse_lang_code, Lang};
use std::env;
use std::fs;

fn get_lang() -> Lang {
    if let Ok(home) = env::var("HOME") {
        let path = format!("{}/.config/omenspace/gui_config.json", home);
        if let Ok(json_str) = fs::read_to_string(&path) {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&json_str) {
                if let Some(lang) = json.get("language").and_then(|v| v.as_str()) {
                    if let Some(parsed) = parse_lang_code(lang) {
                        return parsed;
                    }
                }
            }
        }
    }

    detect_env_lang()
}

pub fn t(key: &str) -> String {
    let lang = get_lang();

    match lang {
        Lang::Tr => match key {
            "title" => "OMEN Hızlı Kontrol",
            "perf_mode" => "Performans Modu",
            "quiet" => "Sessiz",
            "eco_silent" => "Eko / Sessiz",
            "default" => "Varsayılan",
            "balanced" => "Dengeli",
            "performance" => "Performans",
            "max_power" => "Maksimum Güç",
            "fan_mode" => "Fan Modu",
            "auto" => "Otomatik",
            "auto_desc" => "Dinamik soğutma",
            "max" => "Maksimum",
            "max_desc" => "Tam devir",
            "custom" => "Özel",
            "custom_desc" => "Kullanıcı eğrisi",
            "fans" => "Fanlar",
            "battery" => "Pil",
            "close" => "Kapat",
            "gpu_idle" => "Boşta",
            _ => key,
        },
        Lang::Es => match key {
            "title" => "Control Rápido OMEN",
            "perf_mode" => "Modo de rendimiento",
            "quiet" => "Silencioso",
            "eco_silent" => "Eco / Silencioso",
            "default" => "Equilibrado",
            "balanced" => "Uso diario",
            "performance" => "Rendimiento",
            "max_power" => "Máxima potencia",
            "fan_mode" => "Modo de ventilador",
            "auto" => "Automático",
            "auto_desc" => "Curva adaptativa",
            "max" => "Máximo",
            "max_desc" => "Velocidad máxima",
            "custom" => "Personalizado",
            "custom_desc" => "Curva de usuario",
            "fans" => "Ventiladores",
            "battery" => "Batería",
            "close" => "Cerrar",
            "gpu_idle" => "Inactiva",
            _ => key,
        },
        Lang::Zh => match key {
            "title" => "OMEN 快捷控制",
            "perf_mode" => "性能模式",
            "quiet" => "安静",
            "eco_silent" => "节能 / 安静",
            "default" => "平衡",
            "balanced" => "日常均衡",
            "performance" => "狂暴",
            "max_power" => "极致性能",
            "fan_mode" => "风扇模式",
            "auto" => "自动",
            "auto_desc" => "智能温控曲线",
            "max" => "最大",
            "max_desc" => "全速运转",
            "custom" => "自定义",
            "custom_desc" => "自定义曲线",
            "fans" => "风扇",
            "battery" => "电池",
            "close" => "关闭",
            "gpu_idle" => "空闲",
            _ => key,
        },
        Lang::It => match key {
            "title" => "Controllo rapido OMEN",
            "perf_mode" => "Modalità prestazioni",
            "quiet" => "Silenzioso",
            "eco_silent" => "Eco / Silenzioso",
            "default" => "Bilanciata",
            "balanced" => "Uso quotidiano",
            "performance" => "Prestazioni",
            "max_power" => "Massima potenza",
            "fan_mode" => "Ventole",
            "auto" => "Automatica",
            "auto_desc" => "Curva adattiva",
            "max" => "Massima",
            "max_desc" => "Velocità piena",
            "custom" => "Personalizzata",
            "custom_desc" => "Curva personale",
            "fans" => "Ventole",
            "battery" => "Batteria",
            "close" => "Chiudi",
            "gpu_idle" => "Inattiva",
            _ => key,
        },
        Lang::En => match key {
            "title" => "OMEN Quick Control",
            "perf_mode" => "Performance Mode",
            "quiet" => "Quiet",
            "eco_silent" => "Eco / Silent",
            "default" => "Balanced",
            "balanced" => "Everyday use",
            "performance" => "Performance",
            "max_power" => "Max power",
            "fan_mode" => "Fan Mode",
            "auto" => "Auto",
            "auto_desc" => "Adaptive curve",
            "max" => "Max",
            "max_desc" => "Full speed",
            "custom" => "Custom",
            "custom_desc" => "User curve",
            "fans" => "Fans",
            "battery" => "Battery",
            "close" => "Close",
            "gpu_idle" => "Idle",
            _ => key,
        },
    }
    .to_string()
}
