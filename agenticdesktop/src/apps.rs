//! The status page's web UIs: what starts each in the VM, and the link that signs a browser in.
//!
//! OpenClaw, OpenCode and Hermes are not in the VM's image: a first click pulls each one's image and
//! runs it in its own OpenShell sandbox, which reaches only [`MODEL_HOSTS`] and [`Sandbox::hosts`]
//! and keeps its config and sessions. OpenShell's UI is its Dashboard, which the image has.
//!
//! In the VM a user unit holds each UI's loopback port (for a sandbox, `openshell forward`): the same
//! port as on this computer, so the UI's own links work.

use crate::config::GATEWAY_PORT;
use crate::guest::STATE_ROOT;
use serde_json::Value;

pub const OPEN_MARK: &str = "# agenticdesktop:open";

/// Seconds a started UI gets to answer, the image pull not included.
const START_WAIT_SECS: u32 = 240;

/// Model providers and catalogs: what an agent in a sandbox may connect to.
const MODEL_HOSTS: [&str; 10] = [
    "api.anthropic.com",
    "api.openai.com",
    "auth.openai.com",
    "chatgpt.com",
    "openrouter.ai",
    "generativelanguage.googleapis.com",
    "api.x.ai",
    "api.mistral.ai",
    "api.groq.com",
    "api.deepseek.com",
];

/// Where a sandbox may read its image's files from.
const SYSTEM_PATHS: &str =
    "/bin, /sbin, /usr, /lib, /lib64, /etc, /opt, /proc, /dev/urandom, /var/log";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WebApp {
    OpenClaw,
    OpenCode,
    Hermes,
    OpenShell,
}

/// An agent run from its project's container image.
struct Sandbox {
    /// Pinned by digest, for amd64 and arm64 alike.
    image: &'static str,
    /// Set for an image with no working directory its user can write, which OpenShell wants.
    workdir: Option<&'static str>,
    /// The non-root user it runs as.
    uid: u32,
    /// What it may write.
    read_write: &'static str,
    /// The program that may connect out (`*` matches within one path component).
    binary: &'static str,
    /// Besides [`MODEL_HOSTS`].
    hosts: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
    /// The variable that holds the secret made in the VM.
    secret: &'static str,
    command: &'static str,
}

impl WebApp {
    pub const ALL: [WebApp; 4] = [
        WebApp::OpenClaw,
        WebApp::OpenCode,
        WebApp::Hermes,
        WebApp::OpenShell,
    ];

    pub fn id(self) -> &'static str {
        match self {
            WebApp::OpenClaw => "openclaw",
            WebApp::OpenCode => "opencode",
            WebApp::Hermes => "hermes",
            WebApp::OpenShell => "openshell",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            WebApp::OpenClaw => "OpenClaw",
            WebApp::OpenCode => "OpenCode",
            WebApp::Hermes => "Hermes",
            WebApp::OpenShell => "OpenShell",
        }
    }

    /// From the project's repository, pinned by commit.
    pub fn logo(self) -> &'static str {
        match self {
            WebApp::OpenClaw => {
                "https://raw.githubusercontent.com/openclaw/openclaw/c83d11a7c289fa652c142ba587cbd20c9faf15c3/ui/public/favicon-still.svg"
            }
            WebApp::OpenCode => {
                "https://raw.githubusercontent.com/anomalyco/opencode/07c65373387cd49fcc98ae19e943a03c277510d5/packages/ui/src/assets/favicon/favicon.svg"
            }
            WebApp::Hermes => {
                "https://raw.githubusercontent.com/NousResearch/hermes-agent/b59bd9698df511c56707810ed642afb89256bd11/assets/icon-master.svg"
            }
            WebApp::OpenShell => {
                "https://raw.githubusercontent.com/NVIDIA/OpenShell/e2b29f11fdd89bcf21f6846ac4feb4303701417b/docs/brand/assets/openshell-mark.svg"
            }
        }
    }

    pub fn from_id(id: &str) -> Option<WebApp> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }

    /// In the VM and on this computer.
    pub fn port(self) -> u16 {
        match self {
            WebApp::OpenClaw => 17680,
            WebApp::OpenCode => 17673,
            WebApp::Hermes => 17675,
            WebApp::OpenShell => 17674,
        }
    }

    /// Windows' ssh forwards only to a loopback port, which any local user reaches past the gate, so
    /// not for a UI with no login of its own.
    pub fn forwarded(self) -> bool {
        !(cfg!(windows) && self == WebApp::OpenShell)
    }

    /// The user unit in the VM that holds the port.
    pub fn unit(self) -> &'static str {
        match self {
            WebApp::OpenClaw => "agenticdesktop-openclaw.service",
            WebApp::OpenCode => "agenticdesktop-opencode.service",
            WebApp::Hermes => "agenticdesktop-hermes.service",
            WebApp::OpenShell => "agenticdesktop-openshell-console.service",
        }
    }

    /// OpenShell takes 19 characters.
    pub fn sandbox_name(self) -> String {
        format!("agd-{}", self.id())
    }

    fn sandbox(self) -> Option<Sandbox> {
        match self {
            WebApp::OpenClaw => Some(Sandbox {
                image: "ghcr.io/openclaw/openclaw@sha256:8a6713e6a364ef4d624b4847e53839b2f637b93f07410e8aaae81feff6d8b8fb",
                workdir: None,
                uid: 1000,
                // SQLite keeps its temporary files in /var/tmp.
                read_write: "/home/node, /tmp, /var/tmp, /dev/shm, /dev/null",
                binary: "/usr/local/bin/node",
                hosts: &[],
                env: &[("HOME", "/home/node"), ("OPENCLAW_GATEWAY_PORT", "17680")],
                secret: "OPENCLAW_GATEWAY_TOKEN",
                command: "node /app/openclaw.mjs gateway run --allow-unconfigured --bind loopback --auth token",
            }),
            WebApp::OpenCode => Some(Sandbox {
                // 2.6.7
                image: "ghcr.io/anomalyco/opencode@sha256:4904d08514cf5013bff093dbeafdd683bfb0ab32ac491aa68346b27516db2da0",
                workdir: None,
                uid: 1000,
                read_write: "/sandbox, /tmp, /var/tmp, /dev/shm, /dev/null",
                binary: "/usr/local/bin/opencode",
                hosts: &["models.dev", "models.opencode.ai", "opencode.ai"],
                env: &[("HOME", "/sandbox")],
                secret: "OPENCODE_PASSWORD",
                command: "opencode serve --hostname 127.0.0.1 --port 17673",
            }),
            WebApp::Hermes => Some(Sandbox {
                image: "docker.io/nousresearch/hermes-agent@sha256:9e2becbb852d515be0261ae813bffbfc5bd0389446e90e7518f93b4d58be90a0",
                workdir: Some("/sandbox"),
                uid: 10000,
                read_write: "/opt/data, /sandbox, /tmp, /var/tmp, /dev/shm, /dev/null",
                binary: "/opt/hermes/tools/*/bin/python3*",
                hosts: &["inference-api.nousresearch.com", "portal.nousresearch.com"],
                env: &[("HOME", "/opt/data"), ("HERMES_HOME", "/opt/data")],
                secret: "HERMES_DASHBOARD_SESSION_TOKEN",
                // The Webapp, which Hermes' gateway serves.
                command: "sh -c 'PATH=/opt/hermes/.venv/bin:$PATH; hermes config set webapp.enabled true && hermes config set webapp.port 17675 && exec hermes gateway run'",
            }),
            WebApp::OpenShell => None,
        }
    }

    fn unit_text(self) -> String {
        let port = self.port();
        let service = match self {
            WebApp::OpenShell => {
                // Under `openshell.env`'s XDG_CONFIG_HOME.
                let mtls = format!("{STATE_ROOT}/%U/config/openshell/gateways/openshell/mtls");
                format!(
                    "Environment=LISTEN_ADDRESS=127.0.0.1\n\
                     Environment=PORT={port}\n\
                     Environment=AUTH_DISABLED=true\n\
                     Environment=STATIC_DIR=/usr/share/openshell-console\n\
                     Environment=OPENSHELL_GATEWAY_URL=https://127.0.0.1:{GATEWAY_PORT}\n\
                     Environment=GATEWAY_CA_CERT={mtls}/ca.crt\n\
                     Environment=GATEWAY_CLIENT_CERT={mtls}/tls.crt\n\
                     Environment=GATEWAY_CLIENT_KEY={mtls}/tls.key\n\
                     ExecStart=/usr/bin/openshell-console\n\
                     Restart=on-failure"
                )
            }
            _ => format!(
                "EnvironmentFile={STATE_ROOT}/%U/openshell.env\n\
                 ExecStart=/usr/bin/openshell forward start {port} {}\n\
                 Restart=always",
                self.sandbox_name()
            ),
        };
        format!(
            "# Written by agenticdesktop.\n[Unit]\nDescription={} web UI for AgenticDesktop\n\n[Service]\n{service}\nWorkingDirectory=%h\nRestartSec=3\n",
            self.label()
        )
    }

    /// Shell text that installs the unit when it has changed.
    fn install_unit(self) -> String {
        let (unit, text) = (self.unit(), self.unit_text());
        format!(
            r#"tmp=$(mktemp)
cat > "$tmp" <<'EOF'
{text}EOF
if ! sudo -n cmp -s "$tmp" /etc/systemd/user/{unit}; then
  sudo -n install -D -m 0644 "$tmp" /etc/systemd/user/{unit}
  command -v restorecon >/dev/null 2>&1 && sudo -n restorecon /etc/systemd/user/{unit} >/dev/null 2>&1 || true
  systemctl --user daemon-reload
  fresh=1
fi
rm -f "$tmp"
"#
        )
    }

    /// Shell text that makes the agent's secret and sandbox, or starts the sandbox there is.
    fn ensure_sandbox(self, s: &Sandbox) -> String {
        let (id, name) = (self.id(), self.sandbox_name());
        let Sandbox {
            image,
            uid,
            read_write,
            binary,
            secret,
            command,
            ..
        } = s;
        let endpoints: String = MODEL_HOSTS
            .iter()
            .chain(s.hosts)
            .map(|host| format!("      - {{ host: {host}, port: 443 }}\n"))
            .collect();
        let env: String = s
            .env
            .iter()
            .map(|(k, v)| format!("--env {k}={v} "))
            .collect();
        // The image to run, and what makes it when that is not the released one.
        let (repo, digest) = image.split_once('@').unwrap_or((image, ""));
        let (from, build) = match s.workdir {
            None => (image.to_string(), String::new()),
            Some(dir) => {
                let hex = digest.trim_start_matches("sha256:");
                let from = format!(
                    "localhost/agenticdesktop-{id}:{}",
                    &hex[..hex.len().min(12)]
                );
                let build = format!(
                    r#"    if ! podman image exists {from}; then
      empty=$(mktemp -d)
      printf 'FROM {image}\nWORKDIR {dir}\n' | podman build -t {from} -f - "$empty" >"$log" 2>&1 || fail "could not prepare its image"
      rmdir "$empty"
    fi
"#
                );
                (from, build)
            }
        };
        format!(
            r#"random() {{ head -c "$1" /dev/urandom | od -An -tx1 | tr -d ' \n'; }}
(
  flock 9
  if [ ! -s "$root/{id}.env" ]; then
    umask 077
    printf '{secret}=%s\n' "$(random 32)" > "$root/{id}.env.new"
    mv "$root/{id}.env.new" "$root/{id}.env"
  fi
) 9>"$root/{id}.lock"
set -a; . "$root/{id}.env"; set +a
log=$root/{id}.log
fail() {{ echo "$1: $(tr '\r' '\n' < "$log" | grep -v -e '^ *$' -e 'Pulling image' | tail -n 4 | tr '\n' ' ')" >&2; exit 1; }}
# The sandbox's phase, or "none" when OpenShell says there is none.
phase() {{
  if json=$(openshell sandbox get {name} -o json </dev/null 2>"$log"); then
    printf '%s\n' "$json" | sed -n 's/^  "phase": *"\([A-Za-z]*\)".*/\1/p'
  elif grep -q 'sandbox not found' "$log"; then
    echo none
  else
    fail "OpenShell does not answer"
  fi
}}
# Through the engine's API, for its progress. The layers' sizes give the whole.
engine() {{ curl -sS -N --unix-socket "$XDG_RUNTIME_DIR/podman/podman.sock" "$@"; }}
have() {{ [ "$(engine -o /dev/null -w '%{{http_code}}' http://d/images/{image}/json)" = 200 ]; }}
pull() {{
  if have; then return; fi
  say download
  timeout 15 skopeo inspect docker://{image} 2>/dev/null </dev/null |
    awk -F'"' '/"LayersData"/ {{ on = 1 }} on && /"Digest"/ {{ d = $4 }} on && /"Size"/ {{ gsub(/[^0-9]/, ""); print "agd:layer " d " " $0 }}' >&2 || true
  engine -X POST 'http://d/images/create?fromImage={repo}&tag={digest}' 2>&1 |
    tee "$log" | sed -u 's/^/agd:pull /' >&2 || true
  have || {{ grep -o '"error": *".*"' "$log" | tail -n 1 > "$log.err" || true; mv "$log.err" "$log"; fail "could not download its image"; }}
}}
# One start at a time: two would both create the sandbox.
exec 8>"$root/{id}.start.lock"
flock 8
state=$(phase)
case $state in
  Ready) ;;
  none)
    pull
    say sandbox
{build}    cat > "$root/{id}.policy.yaml" <<'EOF'
version: 1
process:
  run_as_user: "{uid}"
  run_as_group: "{uid}"
filesystem_policy:
  include_workdir: true
  read_only: [{SYSTEM_PATHS}]
  read_write: [{read_write}]
network_policies:
  models:
    endpoints:
{endpoints}    binaries:
      - {{ path: "{binary}" }}
EOF
    attempt=$(random 8)
    openshell sandbox create --name {name} --label agenticdesktop-attempt=$attempt --from {from} --policy "$root/{id}.policy.yaml" \
      --no-auto-providers --no-credential-warnings --restart-policy on-failure {env}--env-from {secret} --detach -- {command} >"$log" 2>&1 </dev/null ||
      {{
        # Delete only what this attempt made, never a sandbox of the same name that was there.
        if openshell sandbox list --selector agenticdesktop-attempt=$attempt --names </dev/null 2>/dev/null | grep -qx {name}; then
          openshell sandbox delete {name} </dev/null >/dev/null 2>&1 || true
        fi
        fail "could not create its sandbox"
      }}
    fresh=1
    ;;
  Provisioning | Starting) ;;
  *)
    say sandbox
    openshell sandbox stop {name} </dev/null >/dev/null 2>&1 || true
    openshell sandbox start {name} >"$log" 2>&1 </dev/null || fail "could not start its sandbox"
    fresh=1
    ;;
esac
"#
        )
    }

    /// Shell text that prints what [`WebApp::link`] reads, once the UI answers.
    fn ask(self) -> String {
        let (port, name) = (self.port(), self.sandbox_name());
        // The secret goes to curl on stdin, not on its command line.
        let post = |config: &str, path: &str| {
            format!(
                r#"{config} |
  curl -sS --fail --retry 10 --retry-delay 2 --retry-all-errors --max-time 20 -K - -X POST http://127.0.0.1:{port}{path}"#
            )
        };
        match self {
            // One-time pairing link, from the CLI beside the gateway.
            WebApp::OpenClaw => format!(
                r#"for _ in $(seq 30); do
  if out=$(timeout 60 openshell sandbox exec -n {name} -- openclaw dashboard --json --browser-only </dev/null); then printf '%s\n' "$out"; exit 0; fi
  sleep 2
done
printf '%s\n' "$out" >&2
exit 1"#
            ),
            // One-time pairing code.
            WebApp::OpenCode => post(
                r#"printf 'user = "opencode:%s"\n' "$OPENCODE_PASSWORD""#,
                "/api/pair",
            ),
            // One-time launch ticket.
            WebApp::Hermes => post(
                r#"printf 'header = "X-Hermes-Session-Token: %s"\n' "$HERMES_DASHBOARD_SESSION_TOKEN""#,
                "/api/webapp/window-ticket",
            ),
            WebApp::OpenShell => "echo ok".to_string(),
        }
    }

    /// Run in the VM: starts the UI and asks it for a way in.
    pub fn open_script(self) -> String {
        let (id, label, unit, port) = (self.id(), self.label(), self.unit(), self.port());
        let (needs, sandbox, hint) = match self.sandbox() {
            Some(s) => (
                "openshell",
                self.ensure_sandbox(&s),
                format!("see: agenticdesktop openshell logs {}", self.sandbox_name()),
            ),
            None => (
                "openshell-console",
                String::new(),
                format!("see: journalctl --user -u {unit} in agenticdesktop shell"),
            ),
        };
        let install = self.install_unit();
        let ask = self.ask();
        format!(
            r#"{OPEN_MARK} {id}
set -eu
uid=$(id -u)
root={STATE_ROOT}/$uid
export XDG_RUNTIME_DIR=/run/user/$uid
[ -r "$root/openshell.env" ] || {{ echo "the VM is not set up yet" >&2; exit 1; }}
set -a; . "$root/openshell.env"; set +a
command -v {needs} >/dev/null 2>&1 || {{ echo "{label}'s web UI needs a newer VM image (see the AgenticDesktop README)" >&2; exit 3; }}
say() {{ echo "agd:step $1" >&2; }}
fresh=
{sandbox}say start
{install}systemctl --user reset-failed {unit} 2>/dev/null || true
if [ -n "$fresh" ]; then systemctl --user restart {unit}; else systemctl --user start {unit}; fi
ready=
deadline=$((SECONDS + {START_WAIT_SECS}))
while [ $SECONDS -lt $deadline ]; do
  if curl -sf -o /dev/null --max-time 5 http://127.0.0.1:{port}/; then ready=1; break; fi
  if systemctl --user is-failed --quiet {unit}; then break; fi
  sleep 1
done
[ -n "$ready" ] || {{ echo "{label} did not start; {hint}" >&2; exit 1; }}
say signin
{ask}
"#
        )
    }

    /// The address to open, from the script's output. None for OpenShell, whose way in is
    /// `gate::entry_url`.
    pub fn link(self, stdout: &str) -> Option<String> {
        let origin = format!("http://127.0.0.1:{}/", self.port());
        // A code or ticket that is safe to put in the address.
        let word = |key: &str| {
            let v = first_json(stdout)?;
            let word = v
                .get(key)
                .or_else(|| v.get("data").and_then(|d| d.get(key)))?
                .as_str()?;
            let plain = !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            plain.then(|| word.to_string())
        };
        match self {
            WebApp::OpenClaw => {
                let url = first_json(stdout)?.get("browserUrl")?.as_str()?.to_string();
                url.starts_with(&origin).then_some(url)
            }
            WebApp::OpenCode => Some(format!("{origin}auth/connect/{}", word("code")?)),
            WebApp::Hermes => Some(format!("{origin}webapp/launch#ticket={}", word("ticket")?)),
            WebApp::OpenShell => None,
        }
    }
}

/// The first JSON value among what may be lines of log.
fn first_json(text: &str) -> Option<Value> {
    text.match_indices('{').find_map(|(at, _)| {
        serde_json::Deserializer::from_str(&text[at..])
            .into_iter::<Value>()
            .next()?
            .ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENTS: [WebApp; 3] = [WebApp::OpenClaw, WebApp::OpenCode, WebApp::Hermes];

    #[test]
    fn the_ids_round_trip_and_the_ports_differ() {
        for app in WebApp::ALL {
            assert_eq!(WebApp::from_id(app.id()), Some(app));
            assert!(app.open_script().starts_with(OPEN_MARK));
        }
        assert_eq!(WebApp::from_id("podman"), None);
        let mut ports: Vec<u16> = WebApp::ALL.iter().map(|a| a.port()).collect();
        ports.extend([
            crate::config::GATEWAY_PORT,
            crate::config::HOST_GATEWAY_PORT,
        ]);
        let n = ports.len();
        ports.sort_unstable();
        ports.dedup();
        assert_eq!(ports.len(), n);
    }

    #[test]
    fn an_agent_runs_a_pinned_image_in_its_own_sandbox() {
        for app in AGENTS {
            let s = app.sandbox().unwrap();
            assert!(s.image.contains("@sha256:"), "{}", s.image);
            assert_ne!(s.uid, 0);
            assert!(app.sandbox_name().len() <= 19);
            let script = app.open_script();
            for part in [
                format!("openshell sandbox create --name {}", app.sandbox_name()),
                format!("forward start {} {}", app.port(), app.sandbox_name()),
                format!("--env-from {}", s.secret),
                "network_policies:".to_string(),
                "{ host: api.anthropic.com, port: 443 }".to_string(),
            ] {
                assert!(script.contains(&part), "{}: {part}", app.id());
            }
        }
        assert!(WebApp::OpenShell.sandbox().is_none());
        let hermes = WebApp::Hermes.open_script();
        let built = "localhost/agenticdesktop-hermes:9e2becbb852d";
        for part in ["podman build -t ", "--from "] {
            assert!(hermes.contains(&format!("{part}{built} ")), "{hermes}");
        }
    }

    #[test]
    fn a_link_is_only_taken_for_our_own_address() {
        let claw = |url: &str| {
            WebApp::OpenClaw.link(&format!(
                "note\n{{\n \"ok\": true, \"browserUrl\": \"{url}\"\n}}\n"
            ))
        };
        let good =
            "http://127.0.0.1:17680/#bootstrapToken=abc&gatewayUrl=ws%3A%2F%2F127.0.0.1%3A17680";
        assert_eq!(claw(good).as_deref(), Some(good));
        assert_eq!(claw("http://evil.example/#bootstrapToken=abc"), None);
        assert_eq!(WebApp::OpenClaw.link("{\"ok\": false}"), None);

        let code = |out: &str| WebApp::OpenCode.link(out);
        assert_eq!(
            code("{\"code\":\"a-B_9\",\"expires_in\":300}").as_deref(),
            Some("http://127.0.0.1:17673/auth/connect/a-B_9")
        );
        assert!(code("{\"data\":{\"code\":\"x\"}}").is_some());
        for bad in ["{\"code\":\"../x\"}", "{\"code\":\"\"}", "{}", "nothing"] {
            assert_eq!(code(bad), None, "{bad}");
        }
        assert_eq!(
            WebApp::Hermes.link("{\"ticket\":\"T_1-a\"}").as_deref(),
            Some("http://127.0.0.1:17675/webapp/launch#ticket=T_1-a")
        );
        assert_eq!(WebApp::Hermes.link("{\"ticket\":\"a&b\"}"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_scripts_are_valid_bash() {
        for app in WebApp::ALL {
            let status = std::process::Command::new("bash")
                .args(["-n", "-c", &app.open_script()])
                .status()
                .unwrap();
            assert!(status.success(), "{}", app.id());
        }
    }
}
