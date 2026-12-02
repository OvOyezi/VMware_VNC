fn main() -> std::process::ExitCode {
    let args = vmware_vnc::cli::parser().get_matches();
    let mut runtime = if args.subcommand_name() == Some("mcp") {
        tokio::runtime::Builder::new_multi_thread()
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    let result = runtime
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|rt| rt.block_on(vmware_vnc::cli::run_parsed(args)));
    match result {
        Ok(code) => std::process::ExitCode::from(code),
        Err(error) => {
            eprintln!("{error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
