//! Should a program that is about to start run here or on a peer? Pure: no I/O.

/// What earlier runs showed about the program.
#[derive(Debug, Clone, Default)]
pub struct Profile {
    pub runs: u32,
    pub avg_duration_s: f64,
    pub peak_ram_bytes: u64,
    pub avg_cpu_pct: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Device {
    pub id: String,
    pub ram_free_bytes: u64,
    pub cpu_pct: f64,
    pub cores: u32,
}

#[derive(Debug, Clone)]
pub struct Limits {
    pub ram_reserve_bytes: u64,
    pub cpu_limit_pct: f64,
    pub min_duration_s: f64,
    pub remote_overhead_s: f64,
    pub accept_slower_factor: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Local,
    Remote(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub target: Target,
    pub reason: String,
}

fn local(reason: impl Into<String>) -> Plan {
    Plan { target: Target::Local, reason: reason.into() }
}

/// Slows down as the CPU fills, and speeds up with more cores.
fn estimate(duration_s: f64, device: &Device, origin_cores: u32) -> f64 {
    let load = 1.0 / (1.0 - device.cpu_pct / 100.0).max(0.1);
    duration_s * load * f64::from(origin_cores.max(1)) / f64::from(device.cores.max(1))
}

pub fn decide(profile: &Profile, here: &Device, peers: &[Device], limits: &Limits) -> Plan {
    if profile.runs == 0 {
        return local("first run: learning how heavy it is");
    }
    if profile.avg_duration_s < limits.min_duration_s {
        return local("too short to be worth moving");
    }
    let no_ram = here.ram_free_bytes
        < profile.peak_ram_bytes.saturating_add(limits.ram_reserve_bytes);
    let no_cpu = here.cpu_pct + profile.avg_cpu_pct > limits.cpu_limit_pct;
    if !no_ram && !no_cpu {
        return local("enough headroom here");
    }
    let best = peers
        .iter()
        .filter(|p| {
            p.ram_free_bytes
                >= profile.peak_ram_bytes.saturating_add(limits.ram_reserve_bytes)
        })
        .map(|p| {
            (p, limits.remote_overhead_s + estimate(profile.avg_duration_s, p, here.cores))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1));
    let Some((peer, there_s)) = best else {
        return local("no device with enough free memory");
    };
    let here_s = estimate(profile.avg_duration_s, here, here.cores);
    // Running out of memory is worse than being slower.
    if no_ram || there_s <= here_s * limits.accept_slower_factor {
        let why = if no_ram { "not enough memory here" } else { "CPU is busy here" };
        return Plan {
            target: Target::Remote(peer.id.clone()),
            reason: format!("{why}: about {here_s:.0}s here, {there_s:.0}s on {}", peer.id),
        };
    }
    local("the other device would be slower")
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn limits() -> Limits {
        Limits {
            ram_reserve_bytes: 2 * GB,
            cpu_limit_pct: 85.0,
            min_duration_s: 5.0,
            remote_overhead_s: 2.0,
            accept_slower_factor: 1.2,
        }
    }
    fn profile() -> Profile {
        Profile { runs: 3, avg_duration_s: 100.0, peak_ram_bytes: 2 * GB, avg_cpu_pct: 60.0 }
    }
    fn device(id: &str, free_gb: u64, cpu: f64, cores: u32) -> Device {
        Device { id: id.into(), ram_free_bytes: free_gb * GB, cpu_pct: cpu, cores }
    }

    #[test]
    fn each_rule_keeps_or_moves_as_written() {
        let peer = [device("b", 12, 5.0, 8)];
        let idle = device("a", 12, 5.0, 8);
        let full = device("a", 1, 5.0, 8);
        let busy = device("a", 12, 70.0, 8);
        let fresh = Profile { runs: 0, ..profile() };
        let short = Profile { avg_duration_s: 2.0, ..profile() };
        assert_eq!(decide(&fresh, &full, &peer, &limits()).target, Target::Local);
        assert_eq!(decide(&short, &full, &peer, &limits()).target, Target::Local);
        assert_eq!(decide(&profile(), &idle, &peer, &limits()).target, Target::Local);
        assert_eq!(decide(&profile(), &full, &[], &limits()).target, Target::Local);
        let tight = [device("b", 3, 5.0, 8)];
        assert_eq!(decide(&profile(), &full, &tight, &limits()).target, Target::Local);
        assert_eq!(decide(&profile(), &full, &peer, &limits()).target, Target::Remote("b".into()));
        assert_eq!(decide(&profile(), &busy, &peer, &limits()).target, Target::Remote("b".into()));
        let slow = [device("b", 12, 80.0, 2)];
        assert_eq!(decide(&profile(), &busy, &slow, &limits()).target, Target::Local);
    }
}
