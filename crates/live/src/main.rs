//! The tools on an agentboot stick, one binary (/usr/local/lib/agentboot/ab-live)
//! with a symlink per command: ab-boot, ab-console, ab-status, ab-mount,
//! ab-chroot, ab-wifi. `ab-live <command>` works too; `ab-live signin-check` is
//! for the boot test.

mod boot;
mod console;
mod mount;
mod signin;
mod status;
mod tui;
mod util;

fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    let invoked = std::path::Path::new(&args[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let mut name = invoked;
    args.remove(0);
    if !name.starts_with("ab-") || name == "ab-live" {
        name = format!("ab-{}", args.first().cloned().unwrap_or_default());
        if !args.is_empty() {
            args.remove(0);
        }
    }
    let code = match name.as_str() {
        "ab-boot" => boot::main(),
        "ab-console" => console::main(&args),
        "ab-wifi" => console::main(&["wifi".to_string()]),
        "ab-status" => status::main(&args),
        "ab-mount" => report(mount::mount(&args).map(|_| 0)),
        "ab-chroot" => report(mount::chroot(&args)),
        "ab-signin-check" => signin::check(),
        _ => {
            eprintln!("usage: ab-boot | ab-console [wifi|signin] | ab-status [--line|--claude] | ab-mount [--rw|--unmount] | ab-chroot [command] | ab-wifi | ab-live signin-check");
            2
        }
    };
    std::process::exit(code);
}

fn report(r: anyhow::Result<i32>) -> i32 {
    r.unwrap_or_else(|e| {
        eprintln!("{e}");
        1
    })
}
