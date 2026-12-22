//! One-time permission for virtual input devices on Linux.

use anyhow::Result;

#[cfg(target_os = "linux")]
pub fn allow_input() -> Result<()> {
    use anyhow::{Context, ensure};
    // Whoever is logged in at the screen may create input devices, the same way
    // Steam's own rules do it.
    const SCRIPT: &str = r#"set -e
echo 'KERNEL=="uinput", SUBSYSTEM=="misc", OPTIONS+="static_node=uinput", TAG+="uaccess"' > /etc/udev/rules.d/60-riffle.rules
echo uinput > /etc/modules-load.d/riffle.conf
modprobe uinput
udevadm control --reload
udevadm trigger --action=add /sys/devices/virtual/misc/uinput
"#;
    let root = std::fs::metadata("/proc/self").is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0);
    let program: &[&str] = if root { &["sh", "-c", SCRIPT] } else { &["pkexec", "sh", "-c", SCRIPT] };
    let out = std::process::Command::new(program[0]).args(&program[1..]).output().context("asking for administrator rights")?;
    ensure!(out.status.success(), "Input wasn't allowed: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn allow_input() -> Result<()> {
    anyhow::bail!("nothing to set up on this system")
}
