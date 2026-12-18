use command_space::macos::hotkey::HotkeyPreset;

fn print_usage() {
    eprintln!(
        "command-space — minimal, TLA+-modeled macOS fuzzy app launcher\n\n\
         USAGE:\n\
         \tcommand-space [--hotkey cmd+space|opt+space|ctrl+space] [--open] [--timing] [--bench]\n\n\
         OPTIONS:\n\
         \t--hotkey <preset>  Global hotkey (default: cmd+space)\n\
         \t--open             Show the launcher window immediately on startup\n\
         \t--timing           Print startup phase timings to stderr\n\
         \t--bench            Run deterministic AppKit latency benchmark and exit\n\
         \t-h, --help         Show this help message"
    );
}

fn main() {
    let mut preset = HotkeyPreset::CmdSpace;
    let mut open_immediately = false;
    let mut log_timing = false;
    let mut bench_mode = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                return;
            }
            "--open" => open_immediately = true,
            "--timing" => log_timing = true,
            "--bench" => bench_mode = true,
            "--hotkey" => {
                let Some(val) = args.next() else {
                    eprintln!("error: --hotkey requires a value");
                    std::process::exit(2);
                };
                match HotkeyPreset::parse(&val) {
                    Ok(p) => preset = p,
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(2);
                    }
                }
            }
            other => {
                eprintln!("error: unknown argument '{other}'");
                print_usage();
                std::process::exit(2);
            }
        }
    }

    let res = if bench_mode {
        command_space::macos::run_bench()
    } else {
        command_space::macos::run(preset, open_immediately, log_timing)
    };
    if let Err(err) = res {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
