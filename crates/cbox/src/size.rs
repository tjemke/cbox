//! `--cpus` and `--mem`: how big one box is.
//!
//! The image doesn't depend on the size, so neither does the runner:
//! nix/package.nix makes its `-smp`, `-m` and memory-backend size read these
//! variables, falling back to the image's `microvm.vcpu` and `microvm.mem` when
//! they are unset.

use duct::Expression;

/// What the runner reads. Not the user-facing CBOX_CPUS/CBOX_MEM: those go
/// through the parsers below first, and these are always set or cleared by
/// [`apply`], so nothing unchecked reaches QEMU's command line from the
/// environment cbox was started in.
const VCPUS_VAR: &str = "CBOX_RUNNER_VCPUS";
const MEM_VAR: &str = "CBOX_RUNNER_MEM_MIB";

/// Below this the guest doesn't get as far as a shell with Chrome on it.
const MIN_MEM_MIB: u32 = 1024;

/// Size the runner `cmd` will start. `None` leaves the image's default.
pub fn apply(mut runner: Expression, cpus: Option<u32>, mem_mib: Option<u32>) -> Expression {
    for (var, value) in [(VCPUS_VAR, cpus), (MEM_VAR, mem_mib)] {
        runner = match value {
            Some(v) => runner.env(var, v.to_string()),
            None => runner.env_remove(var),
        };
    }
    runner
}

pub fn parse_cpus(s: &str) -> Result<u32, String> {
    let n: u32 = s
        .trim()
        .parse()
        .map_err(|_| format!("not a whole number of vCPUs: {s:?}"))?;
    if n == 0 {
        return Err("a box needs at least one vCPU".into());
    }
    // More vCPUs than host threads boots, but only time-slices the host's
    // cores; it is almost always a typo.
    if let Ok(host) = std::thread::available_parallelism() {
        if n as usize > host.get() {
            return Err(format!("{n} vCPUs, but this host has {host} threads"));
        }
    }
    Ok(n)
}

/// `16G`, `16GiB`, `12288M`, `12288` (MiB, like microvm.mem) → MiB.
pub fn parse_mem(s: &str) -> Result<u32, String> {
    let t = s.trim().to_ascii_lowercase();
    let split = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let per_unit: u32 = match unit.trim() {
        "" | "m" | "mb" | "mib" => 1,
        "g" | "gb" | "gib" => 1024,
        _ => return Err(format!("not a size: {s:?} (try 16G or 12288M)")),
    };
    let mib = num
        .parse::<u32>()
        .ok()
        .and_then(|n| n.checked_mul(per_unit))
        .ok_or_else(|| format!("not a size: {s:?} (try 16G or 12288M)"))?;
    if mib < MIN_MEM_MIB {
        return Err(format!("{mib} MiB is too little; give a box at least 1G"));
    }
    // QEMU's x86 `microvm` machine hangs at exactly 2 GiB
    // (microvm-nix/microvm.nix#171).
    if cfg!(target_arch = "x86_64") && mib == 2048 {
        return Err("QEMU's microvm machine hangs with exactly 2G; use 2047M or 3G".into());
    }
    Ok(mib)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_takes_mib_or_gib() {
        for (s, mib) in [
            ("16G", 16384),
            ("16g", 16384),
            ("16GiB", 16384),
            (" 16 GB ", 16384),
            ("12288M", 12288),
            ("12288", 12288),
            ("1024", 1024),
        ] {
            assert_eq!(parse_mem(s), Ok(mib), "{s:?}");
        }
        for bad in [
            "",
            "G",
            "16T",
            "1.5G",
            "-4G",
            "512M",
            "0",
            "16 G B",
            "99999999G",
        ] {
            assert!(parse_mem(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cpus_are_positive_and_fit_the_host() {
        assert_eq!(parse_cpus("1"), Ok(1));
        for bad in ["0", "-1", "two", "1.5", ""] {
            assert!(parse_cpus(bad).is_err(), "{bad:?}");
        }
        let host = std::thread::available_parallelism().unwrap().get() as u32;
        assert_eq!(parse_cpus(&host.to_string()), Ok(host));
        assert!(parse_cpus(&(host + 1).to_string()).is_err());
    }

    #[test]
    fn unset_sizes_are_cleared_not_inherited() {
        let script = format!("printf '%s|%s' \"${{{VCPUS_VAR}-unset}}\" \"${{{MEM_VAR}-unset}}\"");
        // As if cbox had been started with it set: in duct the innermost
        // setting wins, so what apply clears stays cleared.
        let sh = duct::cmd("sh", ["-c", &script]);
        let inherited = apply(sh, Some(8), None).env(MEM_VAR, "4096");
        assert_eq!(inherited.read().unwrap(), "8|unset");
    }
}
