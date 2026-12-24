use std::{
    fs,
    path::PathBuf,
    process::{Command, ExitStatus, Stdio, exit},
};

use cargo_metadata::{Message, MetadataCommand};
use clap::{Args, CommandFactory, Parser, Subcommand};
use espflash::{
    Error as EspflashError,
    cli::{
        self,
        config::Config,
        monitor::{check_monitor_args, monitor},
        *,
    },
    flasher::FlashSize,
    image_format::{ImageFormat, ImageFormatKind, Metadata, idf::check_idf_bootloader},
    logging::initialize_logger,
    target::Chip,
    update::check_for_update,
};
use log::{LevelFilter, debug, info};
use miette::{IntoDiagnostic, Result, WrapErr};

use crate::{
    cargo_config::CargoConfig,
    error::{Error, NoTargetError, UnsupportedTargetError},
    package_metadata::PackageMetadata,
};

mod cargo_config;
mod error;
mod package_metadata;

#[derive(Debug, Parser)]
#[clap(
    bin_name = "cargo",
    max_term_width = 100,
    propagate_version = true,
    version
)]
struct Cli {
    #[clap(subcommand)]
    subcommand: CargoSubcommand,
}

#[derive(Debug, Subcommand)]
enum CargoSubcommand {
    #[clap(about)]
    Espflash {
        #[clap(subcommand)]
        subcommand: Commands,

        /// Do not check for updates
        #[clap(
            short = 'S',
            long,
            global = true,
            env = "ESPFLASH_SKIP_UPDATE_CHECK",
            action,
            value_parser = clap::builder::BoolishValueParser::new()
        )]
        skip_update_check: bool,
    },
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print information about a connected target device
    ///
    /// Automatically detects and prints the chip type, crystal frequency, flash
    /// size, chip features, and MAC address of a connected target device.
    BoardInfo(ConnectArgs),
    /// Calculate the MD5 checksum of the given region
    ChecksumMd5(ChecksumMd5Args),
    /// Generate completions for the given shell
    ///
    /// The completions are printed to stdout, and can be redirected as needed.
    /// The directory in which completion scripts are stored differs
    /// depending on which shell is being used; consult your shell's
    /// documentation to determine the appropriate path.
    Completions(CompletionsArgs),
    /// Erase Flash entirely
    EraseFlash(EraseFlashArgs),
    /// Erase specified partitions
    EraseParts(ErasePartsArgs),
    /// Erase specified region
    EraseRegion(EraseRegionArgs),
    /// Flash an application in ELF format to a target device
    ///
    /// First convert the ELF file produced by cargo into the appropriate
    /// binary application image format as required by the ESP32 devices. Once
    /// we have a valid application image, we can write the bootloader,
    /// partition table, and application image to the connected target device.
    ///
    /// Please refer to the ESP-IDF documentation for more information on the
    /// binary image format:
    ///
    /// <https://docs.espressif.com/projects/esp-idf/en/latest/esp32/api-reference/system/app_image_format.html>
    Flash(FlashArgs),
    /// Reset the target device into its ROM bootloader and leave it there
    ///
    /// The application does not run until the device is reset again. The
    /// device is not held in reset: espflash releases its reset line when it
    /// exits.
    HoldInReset(ConnectArgs),
    /// List available serial ports.
    ///
    /// The default behavior is to only list ports of devices known to be used
    /// on development boards.
    ListPorts(ListPortsArgs),
    /// Open the serial monitor without flashing the connected target device
    Monitor(MonitorArgs),
    /// Convert partition tables between CSV and binary format
    ///
    /// Uses the ESP-IDF format for partition tables; please refer to the
    /// ESP-IDF documentation for more information on this format:
    ///
    /// <https://docs.espressif.com/projects/esp-idf/en/latest/esp32/api-guides/partition-tables.html>
    ///
    /// Allows for conversion between formats via the '--to-csv' and
    /// '--to-binary' options, plus the ability to print a partition table
    /// in tabular format.
    PartitionTable(PartitionTableArgs),
    /// Read SPI flash content
    ReadFlash(ReadFlashArgs),
    /// Reset the target device
    Reset(ConnectArgs),
    /// Generate a binary application image and save it to a local disk
    ///
    /// If the '--merge' option is used, then the bootloader, partition table,
    /// and all application segments will be merged into a single binary file.
    /// Otherwise, each segment will be saved as individual binaries, prefixed
    /// with their intended addresses in flash.
    SaveImage(SaveImageArgs),
    /// Write a binary file to a specific address or partition in a target
    /// device's flash
    WriteBin(WriteBinArgs),
}

#[derive(Debug, Args)]
#[non_exhaustive]
struct BuildArgs {
    /// Binary to build and flash
    #[arg(long)]
    pub bin: Option<String>,
    /// Example to build and flash
    #[arg(long)]
    pub example: Option<String>,
    /// Comma delimited list of build features
    #[arg(long, use_value_delimiter = true)]
    pub features: Option<Vec<String>>,
    /// Do not activate the `default` feature
    #[arg(long)]
    pub no_default_features: bool,
    /// Require Cargo.lock and cache are up to date
    #[arg(long)]
    pub frozen: bool,
    /// Require Cargo.lock is up to date
    #[arg(long)]
    pub locked: bool,
    /// Specify a (binary) package within a workspace to be built
    #[arg(long)]
    pub package: Option<String>,
    /// Build the application using the release profile
    #[arg(long)]
    pub release: bool,
    /// Target to build for
    #[arg(long)]
    pub target: Option<String>,
    /// Directory for all generated artifacts
    #[arg(long)]
    pub target_dir: Option<String>,
    /// Unstable (nightly-only) flags to Cargo, see 'cargo -Z help' for details
    #[arg(short = 'Z')]
    pub unstable: Option<Vec<String>>,

    #[clap(flatten)]
    pub flash_config_args: FlashConfigArgs,
}

/// Erase named partitions based on provided partition table
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct ErasePartsArgs {
    /// Connection configuration
    #[clap(flatten)]
    pub connect_args: ConnectArgs,
    /// Labels of the partitions to be erased
    #[arg(value_name = "LABELS", value_delimiter = ',')]
    pub erase_parts: Vec<String>,
    /// Input partition table
    #[arg(long, value_name = "FILE")]
    pub partition_table: Option<PathBuf>,
    /// Specify a (binary) package within a workspace which may provide a
    /// partition table
    #[arg(long)]
    pub package: Option<String>,
}

/// Build and flash an application to a target device
#[derive(Debug, Args)]
#[non_exhaustive]
struct FlashArgs {
    #[clap(flatten)]
    build_args: BuildArgs,
    #[clap(flatten)]
    connect_args: ConnectArgs,
    #[clap(flatten)]
    flash_args: cli::FlashArgs,
    /// Application image format to use [default: the format the ELF image was
    /// built for, or esp-idf]
    #[clap(long)]
    format: Option<ImageFormatKind>,
    /// ESP-IDF format arguments
    #[clap(flatten)]
    idf_format_args: cli::IdfFormatArgs,
    /// Skip compatibility checks (chip revision, image format, etc.). Use with
    /// caution!
    #[clap(long)]
    force: bool,
}

#[derive(Debug, Args)]
#[non_exhaustive]
struct SaveImageArgs {
    #[clap(flatten)]
    build_args: BuildArgs,
    #[clap(flatten)]
    save_image_args: cli::SaveImageArgs,
    /// Application image format to use [default: the format the ELF image was
    /// built for, or esp-idf]
    #[clap(long)]
    format: Option<ImageFormatKind>,
    /// ESP-IDF format arguments
    #[clap(flatten)]
    idf_format_args: cli::IdfFormatArgs,
}

fn main() -> Result<()> {
    miette::set_panic_hook();
    initialize_logger(LevelFilter::Info);

    // Attempt to parse any provided command-line arguments, or print the help
    // message and terminate if the invocation is not correct.
    let cli = Cli::parse();
    let CargoSubcommand::Espflash {
        subcommand: args,
        skip_update_check,
    } = cli.subcommand;
    debug!("{args:#?}, {skip_update_check:#?}");

    // Only check for updates once the command-line arguments have been
    // processed, to avoid printing any update notifications when the help
    // message is displayed.
    if !skip_update_check {
        check_for_update(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    }

    // Load any user configuration, if present.
    let config = Config::load()?;

    // Execute the correct action based on the provided subcommand and its
    // associated arguments.
    match args {
        Commands::BoardInfo(args) => board_info(&args, &config),
        Commands::ChecksumMd5(args) => checksum_md5(&args, &config),
        Commands::Completions(args) => completions(&args, &mut Cli::command(), "cargo"),
        Commands::EraseFlash(args) => erase_flash(args, &config),
        Commands::EraseParts(args) => erase_parts(args, &config),
        Commands::EraseRegion(args) => erase_region(args, &config),
        Commands::Flash(args) => flash(args, &config),
        Commands::HoldInReset(args) => hold_in_reset(args, &config),
        Commands::ListPorts(args) => list_ports(&args, &config.port_config),
        Commands::Monitor(args) => serial_monitor(args, &config),
        Commands::PartitionTable(args) => partition_table(args),
        Commands::ReadFlash(args) => read_flash(args, &config),
        Commands::Reset(args) => reset(args, &config),
        Commands::SaveImage(args) => save_image(args, &config),
        Commands::WriteBin(args) => write_bin(args, &config),
    }
}

#[derive(Debug, Clone)]
struct BuildContext {
    pub artifact_path: PathBuf,
    pub bootloader_path: Option<PathBuf>,
    pub partition_table_path: Option<PathBuf>,
    pub target: String,
}

fn erase_parts(args: ErasePartsArgs, config: &Config) -> Result<()> {
    if args.connect_args.no_stub {
        return Err(EspflashError::StubRequired.into());
    }

    let partition_table = args.partition_table.as_deref().or(config
        .project_config
        .idf_format_args
        .partition_table
        .as_deref());
    let partition_table = match partition_table {
        Some(path) => Some(parse_partition_table(path)?),
        None => None,
    };
    // Find the partitions before connecting, which resets the device
    let partitions = partitions_to_erase(partition_table.as_ref(), Some(args.erase_parts), None)?;

    let mut flasher = connect(&args.connect_args, config, false, false)?;
    let chip = flasher.chip();

    info!(
        "Erasing the following partitions: {:?}",
        partitions
            .iter()
            .map(|part| part.name())
            .collect::<Vec<_>>()
    );

    erase_partitions(&mut flasher, &partitions)?;
    let use_stub = flasher.uses_stub();
    flasher.connection().reset_after(use_stub, chip)?;

    Ok(())
}

fn flash(args: FlashArgs, config: &Config) -> Result<()> {
    let metadata = PackageMetadata::load(&args.build_args.package)?;
    let cargo_config = CargoConfig::load(&metadata.workspace_root, &metadata.package_root);
    // Without `--format`, the image format is only known after the build
    check_flash_frequency(
        args.connect_args.chip,
        args.format.or(config.project_config.format),
        args.flash_args.ram,
        &args.build_args.flash_config_args,
        config,
    )?;

    let build_ctx = build(&args.build_args, &cargo_config, args.connect_args.chip)
        .wrap_err("Failed to build project")?;

    // Read the ELF data from the build path and load it to the target.
    let elf_data = fs::read(build_ctx.artifact_path.clone()).into_diagnostic()?;
    let format = resolve_image_format(args.format, config, &elf_data, args.force)?;

    // A RAM image does not go through the second-stage bootloader
    if args.flash_args.image.check_app_descriptor
        && format == ImageFormatKind::EspIdf
        && !args.flash_args.ram
    {
        check_idf_bootloader(&elf_data)?;
    }

    let mut monitor_args = args.flash_args.monitor_args;
    use_flashed_elf_for_monitor(
        &mut monitor_args,
        &build_ctx.artifact_path,
        args.flash_args.monitor,
    );

    check_monitor_args(
        &args.flash_args.monitor,
        &monitor_args,
        args.connect_args.non_interactive,
    )?;
    check_idf_args(
        format,
        &args.idf_format_args,
        &args.build_args.flash_config_args,
        &args.flash_args.erase_parts,
        &args.flash_args.erase_data_parts,
    )?;

    let mut flasher = connect(
        &args.connect_args,
        config,
        args.flash_args.no_verify,
        args.flash_args.no_skip,
    )?;

    // If the user has provided a flash size via a command-line argument or
    // config, we'll override the detected (or default) value with this.
    if let Some(flash_size) = args.build_args.flash_config_args.flash_size {
        flasher.set_flash_size(flash_size);
    } else if let Some(flash_size) = config.project_config.flash.size {
        flasher.set_flash_size(flash_size);
    }

    let chip = flasher.chip();
    if !chip.supports_build_target(&build_ctx.target) {
        return Err(UnsupportedTargetError::new(&build_ctx.target, chip).into());
    }

    let target_xtal_freq = chip.xtal_frequency(flasher.connection())?;

    // Enforce minimum chip revision from ELF metadata (unless --force or secure
    // download mode).
    if !args.force && !flasher.secure_download_mode() {
        let metadata_min_rev = Metadata::from_bytes(Some(elf_data.as_slice()))
            .min_chip_revision()
            .unwrap_or(0);
        let effective_min_rev = args.flash_args.image.min_chip_rev.max(metadata_min_rev);
        if effective_min_rev > 0 {
            flasher.verify_minimum_revision(effective_min_rev)?;
        }
    }

    let dev_info = print_board_info(&mut flasher)?;
    let detected_chip_revision = dev_info
        .revision
        .map(|(major, minor)| (major * 100 + minor) as u16);
    ensure_chip_compatibility(chip, Some(elf_data.as_slice()))?;

    let mut flash_config = args.build_args.flash_config_args;
    flash_config.flash_size = flash_config
        .flash_size // Use CLI argument if provided
        .or(config.project_config.flash.size) // If no CLI argument, try the config file
        .or_else(|| flasher.flash_detect().ok().flatten()) // Try detecting flash size next
        .or_else(|| Some(FlashSize::default())); // Otherwise, use a reasonable default value

    if args.flash_args.ram {
        flasher.load_elf_to_ram(&elf_data, &mut EspflashProgress::default())?;
        // A reset would boot the application in flash instead
        monitor_args.no_reset = true;
    } else {
        let flash_data = make_flash_data(
            args.flash_args.image,
            &flash_config,
            config,
            chip,
            target_xtal_freq,
        );
        let image_format = make_image_format_with_chip_revision(
            &elf_data,
            &flash_data,
            format,
            config,
            Some(args.idf_format_args),
            build_ctx.bootloader_path,
            build_ctx.partition_table_path,
            detected_chip_revision,
        )?;

        // If using ESP-IDF image format, check if we need to erase partitions.
        if let ImageFormat::EspIdf(idf_format) = &image_format
            && (args.flash_args.erase_parts.is_some() || args.flash_args.erase_data_parts.is_some())
        {
            let partitions = partitions_to_erase(
                Some(&idf_format.partition_table()),
                args.flash_args.erase_parts,
                args.flash_args.erase_data_parts,
            )?;
            erase_partitions(&mut flasher, &partitions)?;
        }

        flash_image(&mut flasher, image_format)?;
        skip_monitor_reset_after_flash(&mut flasher, &mut monitor_args);
    }

    if args.flash_args.monitor {
        let pid = flasher.connection().usb_pid();

        // Without a reset, there is no ROM output at the ROM's baud rate
        if !args.flash_args.ram {
            preprocess_monitor_args(chip, target_xtal_freq, &mut monitor_args);
        }

        let elfs = load_monitor_elfs(Some(elf_data.as_ref()), &monitor_args, &dev_info)?;
        let elf_refs = elfs.refs();

        monitor(
            flasher.into(),
            elf_refs,
            pid,
            monitor_args,
            args.connect_args.non_interactive,
        )
    } else {
        Ok(())
    }
}

fn build(
    build_options: &BuildArgs,
    cargo_config: &CargoConfig,
    chip: Option<Chip>,
) -> Result<BuildContext> {
    let target_env = std::env::var("CARGO_BUILD_TARGET");
    let target = build_options
        .target
        .as_deref()
        .or_else(|| target_env.as_deref().ok())
        .or_else(|| cargo_config.target())
        .ok_or_else(|| NoTargetError::new(chip))?;

    if let Some(chip) = chip
        && !chip.supports_build_target(target)
    {
        return Err(UnsupportedTargetError::new(target, chip).into());
    }

    let mut metadata_cmd = MetadataCommand::new();
    if build_options.no_default_features {
        metadata_cmd.features(cargo_metadata::CargoOpt::NoDefaultFeatures);
    }
    if let Some(features) = &build_options.features {
        metadata_cmd.features(cargo_metadata::CargoOpt::SomeFeatures(features.clone()));
    }
    let metadata = metadata_cmd.exec().into_diagnostic()?;

    // The 'build-std' unstable cargo feature is required to enable
    // cross-compilation for Xtensa targets. If it has not been set then we
    // cannot build the application, and the cause of the (numerous) build
    // errors may not be immediately clear to the user.
    let cfg_has_build_std = cargo_config.has_build_std();
    let opts_has_build_std = build_options
        .unstable
        .clone()
        .map(|ref v| v.iter().any(|s| s.contains("build-std")))
        .unwrap_or_default();
    let xtensa_target = target.starts_with("xtensa-");

    if xtensa_target && !(cfg_has_build_std || opts_has_build_std) {
        return Err(Error::NoBuildStd.into());
    };

    // Build the list of arguments to pass to 'cargo build'. We will always
    // explicitly state the target, as it must be provided as either a
    // command-line argument or in the cargo config file.
    let mut args = vec!["--target".to_string(), target.to_string()];

    if let Some(target_dir) = &build_options.target_dir {
        args.push("--target-dir".to_string());
        args.push(target_dir.to_string());
    }

    if build_options.release {
        args.push("--release".to_string());
    }

    if build_options.locked {
        args.push("--locked".to_string());
    }

    if build_options.frozen {
        args.push("--frozen".to_string());
    }

    if let Some(example) = &build_options.example {
        args.push("--example".to_string());
        args.push(example.to_string());
    }

    if let Some(bin) = &build_options.bin {
        args.push("--bin".to_string());
        args.push(bin.to_string());
    }

    if let Some(package) = &build_options.package {
        args.push("--package".to_string());
        args.push(package.to_string());
    }

    if build_options.no_default_features {
        args.push("--no-default-features".to_string());
    }

    if let Some(features) = &build_options.features {
        args.push("--features".to_string());
        args.push(features.join(","));
    }

    if let Some(unstable) = &build_options.unstable {
        for item in unstable.iter() {
            args.push("-Z".to_string());
            args.push(item.to_string());
        }
    }

    // Invoke the 'cargo build' command, passing our list of arguments.
    let output = Command::new("cargo")
        .arg("build")
        .args(args)
        .args(["--message-format", "json-diagnostic-rendered-ansi"])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .into_diagnostic()?
        .wait_with_output()
        .into_diagnostic()?;

    // Parse build output.
    let messages = Message::parse_stream(&output.stdout[..]);

    // Find artifacts.
    let mut target_artifact = None;
    let mut bootloader_path = None;
    let mut partition_table_path = None;

    for message in messages {
        match message.into_diagnostic()? {
            Message::BuildScriptExecuted(script) => {
                // We can't use the `Index` implementation on `Metadata` because
                // `-Zbuild-std` pulls in dependencies not
                // listed in the metadata which then causes the
                // `Index` implementation to panic.
                let Some(package) = metadata.packages.iter().find(|p| p.id == script.package_id)
                else {
                    continue;
                };

                if package.name.as_str() != "esp-idf-sys" {
                    continue;
                }

                // If the `esp-idf-sys` package is being used, attempt to use
                // the bootloader and partition table compiled
                // by `embuild` instead.
                let build_path = PathBuf::from(script.out_dir).join("build");

                let bl_path = build_path.join("bootloader").join("bootloader.bin");
                let pt_path = build_path
                    .join("partition_table")
                    .join("partition-table.bin");

                if bl_path.exists() && bl_path.is_file() {
                    bootloader_path = Some(bl_path);
                }

                if pt_path.exists() && pt_path.is_file() {
                    partition_table_path = Some(pt_path);
                }
            }
            Message::CompilerArtifact(artifact) if artifact.executable.is_some() => {
                if target_artifact.is_some() {
                    return Err(Error::MultipleArtifacts.into());
                } else {
                    target_artifact = Some(artifact);
                }
            }
            Message::CompilerMessage(message) => {
                if let Some(rendered) = message.message.rendered {
                    print!("{rendered}");
                }
            }
            // Ignore all other messages.
            _ => (),
        }
    }

    // Check if the command succeeded, otherwise return an error. Any error
    // messages occurring during the build are shown above, when the
    // compiler messages are rendered.
    if !output.status.success() {
        exit_with_process_status(output.status);
    }

    // If no target artifact was found, we don't have a path to return.
    let target_artifact = target_artifact.ok_or(Error::NoArtifact)?;
    let artifact_path = target_artifact.executable.unwrap().into();

    let build_ctx = BuildContext {
        artifact_path,
        bootloader_path,
        partition_table_path,
        target: target.to_owned(),
    };

    Ok(build_ctx)
}

fn save_image(args: SaveImageArgs, config: &Config) -> Result<()> {
    let metadata = PackageMetadata::load(&args.build_args.package)?;
    let cargo_config = CargoConfig::load(&metadata.workspace_root, &metadata.package_root);
    let chip = args.save_image_args.chip;

    let build_ctx = build(&args.build_args, &cargo_config, Some(chip))?;
    let elf_data = fs::read(&build_ctx.artifact_path).into_diagnostic()?;

    let format = resolve_image_format(args.format, config, &elf_data, true)?;
    check_idf_args(
        format,
        &args.idf_format_args,
        &args.build_args.flash_config_args,
        &None,
        &None,
    )?;

    if args.save_image_args.image.check_app_descriptor && format == ImageFormatKind::EspIdf {
        check_idf_bootloader(&elf_data)?;
    }

    // Since we have no `Flasher` instance and as such cannot print the board
    // information, we will print whatever information we _do_ have.
    println!("Chip type:         {}", args.save_image_args.chip);
    println!("Merge:             {}", args.save_image_args.merge);
    println!("Skip padding:      {}", args.save_image_args.skip_padding);

    let mut flash_config = args.build_args.flash_config_args;
    flash_config.flash_size = flash_config
        .flash_size // Use CLI argument if provided
        .or(config.project_config.flash.size) // If no CLI argument, try the config file
        .or_else(|| Some(FlashSize::default())); // Otherwise, use a reasonable default value

    let xtal_freq = args
        .save_image_args
        .xtal_freq
        .unwrap_or(args.save_image_args.chip.default_xtal_frequency());

    let flash_data = make_flash_data(
        args.save_image_args.image,
        &flash_config,
        config,
        args.save_image_args.chip,
        xtal_freq,
    );
    let image_format = make_image_format(
        &elf_data,
        &flash_data,
        format,
        config,
        Some(args.idf_format_args),
        build_ctx.bootloader_path,
        build_ctx.partition_table_path,
    )?;

    save_elf_as_image(
        args.save_image_args.file,
        flash_data.flash_settings.size,
        args.save_image_args.merge,
        args.save_image_args.skip_padding,
        image_format,
    )?;

    Ok(())
}

#[cfg(unix)]
fn exit_with_process_status(status: ExitStatus) -> ! {
    use std::os::unix::process::ExitStatusExt;
    let code = status.code().or_else(|| status.signal()).unwrap_or(1);

    exit(code)
}

#[cfg(not(unix))]
fn exit_with_process_status(status: ExitStatus) -> ! {
    let code = status.code().unwrap_or(1);

    exit(code)
}
