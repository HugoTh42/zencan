fn main() {
    if let Err(e) =
        zencan_build::build_node_from_device_config("EXAMPLE1", "device_configs/example1.toml")
    {
        eprintln!("Error building node from example1.toml: {}", e);
        std::process::exit(1);
    }
    if let Err(e) = zencan_build::build_node_from_device_config(
        "EXAMPLE2",
        "device_configs/example2_bootloader_app.toml",
    ) {
        eprintln!(
            "Error building node from example2_bootloader_app.toml: {}",
            e
        );
        std::process::exit(1);
    }
    if let Err(e) = zencan_build::build_node_from_device_config(
        "EXAMPLE3",
        "device_configs/example3_bootloader.toml",
    ) {
        eprintln!("Error building node from example3_bootloader.toml: {}", e);
        std::process::exit(1);
    }
    if let Err(e) =
        zencan_build::build_node_from_device_config("EXAMPLE4", "device_configs/example4_fd.toml")
    {
        eprintln!("Error building node from example4_fd.toml: {}", e);
        std::process::exit(1);
    }
    if let Err(e) =
        zencan_build::build_node_from_device_config("EXAMPLE5", "device_configs/example5_emcy.toml")
    {
        eprintln!("Error building node from example5_emcy.toml: {}", e);
        std::process::exit(1);
    }
    if let Err(e) = zencan_build::build_node_from_device_config(
        "EXAMPLE6",
        "device_configs/example6_fd_mappings.toml",
    ) {
        eprintln!("Error building node from example6_fd_mappings.toml: {}", e);
        std::process::exit(1);
    }
    if let Err(e) = zencan_build::build_node_from_device_config(
        "EXAMPLE7",
        "device_configs/example7_few_mappings.toml",
    ) {
        eprintln!("Error building node from example7_few_mappings.toml: {}", e);
        std::process::exit(1);
    }
}
