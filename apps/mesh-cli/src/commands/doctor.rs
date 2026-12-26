//! `mesh doctor`: read-only checks of what streaming and offload depend on.

use std::process::Command;

use crate::error::{CliError, EXIT_OK};

const CHECKS: &[(&str, &str)] = &[
    ("Apollo", "$s=Get-Service ApolloService -EA 0; if(Test-Path \"$env:ProgramFiles\\Apollo\\sunshine.exe\"){'installed, service '+$(if($s){$s.Status}else{'not registered'})}else{'not installed'}"),
    ("Sunshine", "$s=Get-Service SunshineService -EA 0; $p=\"$env:ProgramFiles\\Sunshine\\sunshine.exe\",\"$env:ProgramFiles\\Mesh-Compute\\sunshine\\sunshine.exe\"|?{Test-Path $_}|Select -First 1; if($p){\"$p, service \"+$(if($s){$s.Status}else{'not registered'})}else{'not installed'}"),
    ("Both streamers running", "$a=@(Get-Service ApolloService,SunshineService -EA 0|?{$_.Status -eq 'Running'}); if($a.Count -gt 1){'YES - stop one, they use the same ports'}else{'no'}"),
    ("Display adapters", "(Get-PnpDevice -Class Display -PresentOnly -EA 0|%{$_.FriendlyName}) -join ', '"),
    ("Hybrid graphics", "if(@(Get-CimInstance Win32_VideoController|?{$_.Name -notmatch 'Virtual'}).Count -gt 1){'yes: a game and the captured screen may use different GPUs'}else{'no'}"),
    ("Network", "(Get-NetConnectionProfile|%{$_.Name+' = '+$_.NetworkCategory}) -join ', '"),
    ("Administrator", "if(([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole('Administrators')){'yes'}else{'no (needed to change decide-before-start)'}"),
    ("Decide before start", "$k='HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Image File Execution Options'; $on='python.exe','node.exe','ffmpeg.exe','blender.exe'|?{(Get-ItemProperty \"$k\\$_\" -EA 0).MeshManaged -eq 1}; if($on){$on -join ', '}else{'off for every program'}"),
    ("Tools", "('python','node','ffmpeg','blender','java','go','llama-cli','llama-server'|%{$_+': '+$(if(Get-Command $_ -EA 0){'found'}else{'missing'})}) -join ', '"),
    ("llama.cpp split", "$v=[Environment]::GetEnvironmentVariable('LLAMA_ARG_RPC','User'); if($v){$v}else{'off'}"),
];

pub fn execute() -> Result<u8, CliError> {
    for (name, script) in CHECKS {
        let answer = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "could not check".into());
        println!("{name:<24}{answer}");
    }
    Ok(EXIT_OK)
}
