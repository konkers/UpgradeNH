mod release;

use std::process::ExitCode;

use boatswain::{Aggregate, CargoOptions, Emoji, Task, Toolchain, tasks};

fn main() -> ExitCode {
    let tasks = [
        tasks::fmt(CargoOptions::new(Toolchain::Nightly)),
        tasks::machete(CargoOptions::default()),
        tasks::deny(CargoOptions::default()),
        tasks::clippy(CargoOptions::default()),
        tasks::doc(CargoOptions::default()),
        tasks::check(CargoOptions::default()),
        tasks::test(CargoOptions::default()),
        build_release(),
        release::package_task(),
        release::prepare_task(),
        release::publish_task(),
    ];

    const CI_TASKS: &[&str] = &["fmt", "machete", "deny", "clippy", "doc", "test"];

    let aggregates = [
        // Local developer check (cheapest first): runs every check while
        // skipping the slow LTO release build (`opt-level = "z"`, `lto = true`)
        // and archive packaging.
        Aggregate {
            name: "ci",
            about: "Run all checks (fmt, machete, deny, clippy, doc, tests)",
            tasks: CI_TASKS.iter().copied().map(String::from).collect(),
        },
        // Full CI and release matrix pipeline: runs the exact same `ci` checks
        // plus the LTO release build and platform archive packaging.
        Aggregate {
            name: "ci-build",
            about: "Run all `ci` checks plus release build and archive packaging",
            tasks: CI_TASKS
                .iter()
                .chain(&["build-release", "package"])
                .copied()
                .map(String::from)
                .collect(),
        },
    ];

    boatswain::run(&tasks, &aggregates)
}

fn build_release() -> Task {
    Task {
        name: "build-release",
        about: "Build release binaries for GUI and CLI",
        status: "Building release binaries",
        emoji: Emoji("🔨 ", ""),
        install_hint: None,
        success_report: None,
        run: Box::new(|ctx| {
            ctx.cargo(CargoOptions::default())
                .args([
                    "build",
                    "--release",
                    "--locked",
                    "-p",
                    "upgradenh-gui",
                    "-p",
                    "upgradenh-cli",
                ])
                .run()
        }),
    }
}
