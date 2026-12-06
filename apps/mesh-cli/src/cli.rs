//! Command-line surface for `mesh`.

use clap::Parser;

use crate::commands::{Commands, GlobalArgs};

#[derive(Parser, Debug)]
#[command(
    name = "mesh",
    version,
    about = "Mesh-Compute command-line client",
    long_about = "Run a command through the local Mesh-Compute agent, inspect the agent and \
                  coordinator, and manage pairing. Workloads always go through the agent so \
                  admission and placement stay automatic.",
    subcommand_required = true,
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,
    #[command(subcommand)]
    pub command: Commands,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn workload(argv: &[&str]) -> Vec<String> {
        let cli = Cli::try_parse_from(argv).expect("arguments parse");
        match cli.command {
            Commands::Run(args) => args.workload().expect("program present").1.to_vec(),
            other => panic!("expected run, got {other:?}"),
        }
    }

    #[test]
    fn clap_configuration_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn run_after_double_dash_takes_the_whole_workload() {
        assert_eq!(workload(&["mesh", "run", "--", "echo", "hi"]), vec!["hi"]);
        let cli = Cli::try_parse_from(["mesh", "run", "--", "echo", "hi"]).expect("parse");
        match cli.command {
            Commands::Run(args) => {
                let (program, rest) = args.workload().expect("program");
                assert_eq!(program, "echo");
                assert_eq!(rest, ["hi"]);
            }
            other => panic!("expected run, got {other:?}"),
        }
    }

    #[test]
    fn run_keeps_flags_after_the_program_as_program_arguments() {
        // `-n` belongs to `echo`, not to `mesh`.
        assert_eq!(
            workload(&["mesh", "run", "echo", "-n", "hi"]),
            vec!["-n", "hi"]
        );
        assert_eq!(
            workload(&["mesh", "run", "--", "sh", "-c", "echo hi"]),
            vec!["-c", "echo hi"]
        );
    }

    #[test]
    fn run_flags_before_the_program_are_parsed_by_mesh() {
        let cli = Cli::try_parse_from([
            "mesh",
            "run",
            "--name",
            "job",
            "--timeout-ms",
            "500",
            "--memory-mb",
            "512",
            "--cpus",
            "1.5",
            "--gpu",
            "echo",
            "hi",
        ])
        .expect("parse");
        match cli.command {
            Commands::Run(args) => {
                assert_eq!(args.name.as_deref(), Some("job"));
                assert_eq!(args.timeout_ms, Some(500));
                assert_eq!(args.memory_bytes().expect("memory"), Some(512 * 1024 * 1024));
                assert_eq!(args.cpu_millis().expect("cpus"), Some(1500));
                assert!(args.gpu);
                let (program, rest) = args.workload().expect("program");
                assert_eq!(program, "echo");
                assert_eq!(rest, ["hi"]);
            }
            other => panic!("expected run, got {other:?}"),
        }
    }

    #[test]
    fn run_without_a_program_is_a_usage_error() {
        let cli = Cli::try_parse_from(["mesh", "run"]).expect("run with no workload parses");
        match cli.command {
            Commands::Run(args) => {
                let error = args.workload().expect_err("no program");
                assert_eq!(error.code, crate::error::EXIT_USAGE);
                assert!(error.message.contains("missing program"));
            }
            other => panic!("expected run, got {other:?}"),
        }

        let cli = Cli::try_parse_from(["mesh", "run", "--"]).expect("bare -- parses");
        match cli.command {
            Commands::Run(args) => assert!(args.workload().is_err()),
            other => panic!("expected run, got {other:?}"),
        }
    }

    #[test]
    fn global_flags_work_before_and_after_the_subcommand() {
        let before = Cli::try_parse_from(["mesh", "--port", "9798", "status"]).expect("parse");
        assert_eq!(before.global.port, Some(9798));

        let after = Cli::try_parse_from(["mesh", "status", "--port", "9799"]).expect("parse");
        assert_eq!(after.global.port, Some(9799));

        let run = Cli::try_parse_from([
            "mesh",
            "run",
            "--data-dir",
            "D:/agent",
            "--",
            "echo",
            "hi",
        ])
        .expect("parse");
        assert_eq!(run.global.data_dir, Some("D:/agent".into()));
    }

    #[test]
    fn invalid_numeric_flags_are_rejected() {
        assert!(Cli::try_parse_from(["mesh", "run", "--timeout-ms", "soon", "--", "true"]).is_err());
        assert!(Cli::try_parse_from(["mesh", "run", "--memory-mb", "-1", "--", "true"]).is_err());
        assert!(Cli::try_parse_from(["mesh", "run", "--cpus", "many", "--", "true"]).is_err());
    }

    #[test]
    fn panic_subcommand_parses_with_optional_reason_and_json() {
        let plain = Cli::try_parse_from(["mesh", "panic"]).expect("panic parses");
        match plain.command {
            Commands::Panic(args) => {
                assert!(args.reason.is_none());
                assert!(!args.json);
            }
            other => panic!("expected panic, got {other:?}"),
        }

        let with_flags = Cli::try_parse_from([
            "mesh",
            "--port",
            "9797",
            "panic",
            "--reason",
            "manual abort",
            "--json",
        ])
        .expect("panic with flags parses");
        assert_eq!(with_flags.global.port, Some(9797));
        match with_flags.command {
            Commands::Panic(args) => {
                assert_eq!(args.reason.as_deref(), Some("manual abort"));
                assert!(args.json);
            }
            other => panic!("expected panic, got {other:?}"),
        }
    }
}
