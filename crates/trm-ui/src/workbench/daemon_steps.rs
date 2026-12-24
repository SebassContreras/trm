//! What has to be ready before a daemon can be reached, for each way to connect.

/// Something to do once, and the command that does it.
pub struct Step {
    pub text: &'static str,
    pub command: Option<String>,
}

fn step(text: &'static str, command: impl Into<Option<&'static str>>) -> Step {
    Step {
        text,
        command: command.into().map(str::to_owned),
    }
}

/// In this PC, inside WSL.
pub fn wsl() -> Vec<Step> {
    vec![step(
        "Install trm-daemon in that distro. From the trm repository, inside WSL:",
        "./scripts/dev-restart.sh --release",
    )]
}

/// In another computer. `host`, `user` and `port` are what the form has so far.
pub fn ssh(host: &str, user: &str, port: &str, with_key: bool) -> Vec<Step> {
    let mut steps = vec![
        step(
            "On the other computer, install the SSH server. If it runs Windows, do it inside WSL:",
            "sudo apt install openssh-server && sudo systemctl enable --now ssh",
        ),
        step(
            "Copy trm-daemon and trm to ~/.local/bin there, from the same version of trm as this app.",
            None,
        ),
        step(
            "Only if it runs Windows: set networkingMode=mirrored in its .wslconfig, and let the local network in from PowerShell as administrator:",
            "New-NetFirewallHyperVRule -Name WSL-SSH -DisplayName 'WSL SSH' -Direction Inbound -VMCreatorId '{40E0AC32-46A5-438A-A0B2-2B479E8F2E90}' -Protocol TCP -LocalPorts 22 -RemoteAddresses 192.168.0.0/16,10.0.0.0/8,172.16.0.0/12",
        ),
        step(
            "To know its address, run there:",
            "ip route get 1.1.1.1 | grep -oP 'src \\K\\S+'",
        ),
    ];
    if with_key {
        let or =
            |value: &str, unknown: &str| if value.is_empty() { unknown } else { value }.to_owned();
        let port = match port {
            "" => String::new(),
            port => format!("-p {port} "),
        };
        let account = format!("{port}{}@{}", or(user, "user"), or(host, "address"));
        steps.push(step(
            "On this PC, create a key if you have none, in PowerShell:",
            "ssh-keygen -t ed25519",
        ));
        steps.push(Step {
            text: "Authorize it there; it asks for the password this one time:",
            command: Some(format!(
                "type $env:USERPROFILE\\.ssh\\id_ed25519.pub | ssh {account} \"mkdir -p ~/.ssh && chmod 700 ~/.ssh && cat >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys\""
            )),
        });
    }
    steps
}
