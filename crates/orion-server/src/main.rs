fn main() {
    match orion_server::boot_from_process_env() {
        Ok(listener) => {
            // Later cards accept connections. Hold the bound socket.
            std::thread::park();
            drop(listener);
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
}
