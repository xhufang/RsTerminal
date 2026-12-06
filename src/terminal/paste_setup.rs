use uuid::Uuid;

pub(crate) const REQUIRED: &str = "The shell needs bracketed paste to accept line breaks or tabs.";

#[derive(Clone, Copy)]
pub(crate) enum Shell {
    Bash,
    Zsh,
}

#[derive(Clone, Copy)]
pub(crate) enum Reply {
    Detected(Shell),
    Unsupported,
    Enabled,
    SaveFailed,
}

pub(crate) fn probe(id: Uuid) -> String {
    format!(
        r#"builtin printf '\033]777;rs-terminal-paste;{id};probe;%s;%s\007' "${{BASH_VERSINFO[0]-}}" "${{ZSH_VERSION-}}""#,
    )
}

const ZSH_SETTING: &str = r#"zle_bracketed_paste=( $'\e[?2004h' $'\e[?2004l' )"#;

pub(crate) fn enable(id: Uuid, shell: Shell, permanent: bool) -> String {
    let report =
        |status| format!(r#"builtin printf '\033]777;rs-terminal-paste;{id};{status}\007'"#);
    let enabled = report("enabled");
    let unsupported = report("unsupported");
    let save_failed = report("save-failed");
    let (activate, setting, path) = match shell {
        Shell::Bash => (
            r#"builtin bind 'set enable-bracketed-paste on' && builtin bind -v | command grep -Fxq 'set enable-bracketed-paste on'"#,
            "set enable-bracketed-paste on",
            r#""${INPUTRC:-$HOME/.inputrc}""#,
        ),
        Shell::Zsh => (ZSH_SETTING, ZSH_SETTING, r#""${ZDOTDIR-$HOME}/.zshrc""#),
    };
    let save = if permanent {
        let setting = format!("'{}'", setting.replace('\'', r#"'\''"#));
        let defaults = match shell {
            Shell::Bash => {
                r#"if [ -r /etc/inputrc ]; then builtin printf '%s\n' '$include /etc/inputrc'; fi; "#
            }
            Shell::Zsh => "",
        };
        format!(
            r#"if (
                path={path};
                case "$HOME" in /*) ;; *) exit 1;; esac;
                case "$path" in */../*|*/..) exit 1;; "$HOME"/*) ;; *) exit 1;; esac;
                [ ! -L "$path" ] &&
                if [ -f "$path" ]; then
                    [ "$(command tail -n 1 "$path")" = {setting} ]
                    || builtin printf '\n%s\n' {setting} >> "$path";
                elif [ ! -e "$path" ]; then
                    umask 077;
                    set -C;
                    {{ {defaults}builtin printf '%s\n' {setting}; }} > "$path";
                else
                    exit 1;
                fi
            ); then {enabled}; else {save_failed}; fi"#,
        )
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ")
    } else {
        enabled
    };
    format!("if {activate}; then {save}; else {unsupported}; fi")
}

pub(crate) fn parse(params: &[&[u8]]) -> Option<(Uuid, Reply)> {
    let [kind, name, id, status, details @ ..] = params else {
        return None;
    };
    if *kind != b"777" || *name != b"rs-terminal-paste" {
        return None;
    }
    let id = Uuid::try_parse_ascii(id).ok()?;
    let reply = match (*status, details) {
        (b"probe", [bash, _]) if bash.first().is_some_and(u8::is_ascii_digit) => {
            Reply::Detected(Shell::Bash)
        }
        (b"probe", [_, zsh]) if zsh.first().is_some_and(u8::is_ascii_digit) => {
            Reply::Detected(Shell::Zsh)
        }
        (b"probe" | b"unsupported", _) => Reply::Unsupported,
        (b"enabled", []) => Reply::Enabled,
        (b"save-failed", []) => Reply::SaveFailed,
        _ => return None,
    };
    Some((id, reply))
}
