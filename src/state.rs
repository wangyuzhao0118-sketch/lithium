//! 记住界面状态（上次的服务器、功能页、侧栏开关、终端栏宽度等），下次启动时恢复。
//! 存在 ~/Library/Application Support/sshdesk/state，每行一个 key=value。
use std::path::PathBuf;

#[derive(Clone, PartialEq, Debug)]
pub struct UiState {
    pub host: Option<String>,
    pub tab: String,
    pub show_left: bool,
    pub show_right: bool,
    pub right_w: f32,
    pub show_hidden: bool,
    pub right_mode: String,
    /// 配色主题的 key（见 theme::THEMES）
    pub theme: String,
    /// 终端字体、字号、行距
    pub term_font: String,
    pub term_size: f32,
    pub term_line: f32,
}

impl Default for UiState {
    fn default() -> Self {
        Self { host: None, tab: "overview".into(), show_left: true, show_right: true, right_w: 560.0, show_hidden: true, right_mode: "terminal".into(), theme: "dark".into(),
            term_font: "Menlo".into(), term_size: 13.0, term_line: 1.32 }
    }
}

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("sshdesk").join("state"))
}

impl UiState {
    pub fn load() -> Self {
        path().and_then(|p| std::fs::read_to_string(p).ok()).map(|s| Self::parse(&s)).unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, self.serialize());
    }

    pub fn parse(s: &str) -> Self {
        let mut st = Self::default();
        for line in s.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            let b = v == "1" || v == "true";
            match k.trim() {
                "host" if !v.is_empty() => st.host = Some(v.to_string()),
                "tab" => st.tab = v.to_string(),
                "show_left" => st.show_left = b,
                "show_right" => st.show_right = b,
                "right_w" => st.right_w = v.parse().unwrap_or(st.right_w),
                "show_hidden" => st.show_hidden = b,
                "right_mode" => st.right_mode = v.to_string(),
                "theme" => st.theme = v.to_string(),
                "term_font" if !v.is_empty() => st.term_font = v.to_string(),
                "term_size" => st.term_size = v.parse().unwrap_or(st.term_size),
                "term_line" => st.term_line = v.parse().unwrap_or(st.term_line),
                _ => {}
            }
        }
        st
    }

    pub fn serialize(&self) -> String {
        format!(
            "host={}\ntab={}\nshow_left={}\nshow_right={}\nright_w={:.0}\nshow_hidden={}\nright_mode={}\ntheme={}\nterm_font={}\nterm_size={}\nterm_line={}\n",
            self.host.as_deref().unwrap_or(""),
            self.tab,
            self.show_left as u8,
            self.show_right as u8,
            self.right_w,
            self.show_hidden as u8,
            self.right_mode,
            self.theme,
            self.term_font,
            self.term_size,
            self.term_line,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let st = UiState {
            host: Some("myserver".into()),
            tab: "files".into(),
            show_left: false,
            show_right: true,
            right_w: 640.0,
            show_hidden: false,
            right_mode: "disk".into(),
            theme: "light".into(),
            term_font: "JetBrainsMono Nerd Font Mono".into(),
            term_size: 14.0,
            term_line: 1.5,
        };
        assert_eq!(UiState::parse(&st.serialize()), st);
        assert_eq!(UiState::parse("garbage\nright_w=abc\n"), UiState::default());
    }
}
