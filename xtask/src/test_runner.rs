use std::{
    env,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use clap::{ArgAction, Args, ValueEnum};
use log::info;
use serde::Serialize;
use serialport::SerialPortType;
use tempfile::TempDir;

use crate::Result;

const SUPPORTED_CHIPS: [&str; 13] = [
    "esp32", "esp32c2", "esp32c3", "esp32c5", "esp32c6", "esp32c61", "esp32h2", "esp32h21",
    "esp32h4", "esp32p4", "esp32s2", "esp32s3", "esp32s31",
];

/// Chips with direct-boot test firmware
const DIRECT_BOOT_CHIPS: [&str; 2] = ["esp32c6", "esp32s3"];

/// Chips with `flash --ram` test firmware
const RAM_CHIPS: [&str; 6] = [
    "esp32c2", "esp32c5", "esp32c6", "esp32c61", "esp32h2", "esp32s3",
];

/// Espressif USB vendor ID
const ESPRESSIF_VID: u16 = 0x303a;
/// USB product ID of the USB-Serial-JTAG peripheral
const USB_SERIAL_JTAG_PID: u16 = 0x1001;

type SpawnedCommand = (
    Child,
    Arc<Mutex<String>>,
    thread::JoinHandle<()>,
    thread::JoinHandle<()>,
);

struct CommandOutput {
    status: ExitStatus,
    output: String,
    timed_out: bool,
}

/// Serial console the test firmware prints to
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Console {
    /// UART0, through an external USB-UART bridge
    Uart,
    /// The native USB-Serial-JTAG peripheral
    Usb,
}

impl Console {
    /// Console of the port selected by `ESPFLASH_PORT`: USB-Serial-JTAG if the
    /// port reports its USB IDs, UART otherwise.
    pub fn detect() -> Self {
        let usb_serial_jtag = env::var_os("ESPFLASH_PORT")
            .and_then(|port| port_type(Path::new(&port)))
            .is_some_and(|port_type| {
                matches!(
                    port_type,
                    SerialPortType::UsbPort(usb)
                        if usb.vid == ESPRESSIF_VID && usb.pid == USB_SERIAL_JTAG_PID
                )
            });

        if usb_serial_jtag {
            Console::Usb
        } else {
            Console::Uart
        }
    }
}

/// Type of the serial port `port`, which may be a symlink.
pub fn port_type(port: &Path) -> Option<SerialPortType> {
    // HIL runners select ports through symlinks, e.g. `/dev/serial_ports/usb`,
    // so compare the resolved device nodes.
    let port = fs::canonicalize(port).ok()?;
    serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .find(|info| fs::canonicalize(&info.port_name).is_ok_and(|name| name == port))
        .map(|info| info.port_type)
}

/// Arguments for running tests
#[derive(Debug, Args)]
pub struct RunTestsArgs {
    /// Which test to run (or "all" to run all tests)
    #[clap(default_value = "all")]
    pub test: String,

    /// Chip target
    #[clap(
        short,
        long,
        value_parser = clap::builder::PossibleValuesParser::new(SUPPORTED_CHIPS)
    )]
    pub chip: Option<String>,

    /// Maximum duration of each command, in seconds
    #[clap(short, long, default_value = "60")]
    pub timeout: u64,

    /// Do not build espflash; find it in PATH instead
    #[arg(long = "no-build", action = ArgAction::SetFalse, default_value_t = true)]
    pub build_espflash: bool,

    /// espflash executable to test (also disables the local build)
    #[arg(long, value_name = "PATH")]
    pub espflash: Option<PathBuf>,

    /// Baud rate for hardware tests that use the flash stub. Other tests,
    /// e.g. board-info, keep the default rate.
    #[arg(long, value_name = "BAUD")]
    pub baud: Option<u32>,

    /// Run extended hardware command and option coverage
    #[arg(long)]
    pub extended: bool,

    /// Run the subset supported in secure download mode
    #[arg(long)]
    pub sdm: bool,

    /// Serial console of the port under test, which selects the firmware
    /// that prints to it [default: detected from the USB IDs of
    /// `ESPFLASH_PORT`, falling back to uart]
    #[arg(long, value_enum)]
    pub console: Option<Console>,
}

/// A struct to manage and run tests for espflash.
pub struct TestRunner {
    /// The workspace directory where the tests are located
    pub workspace: PathBuf,
    /// Temporary directory for the tests output (e.g. *.bin)
    pub tests_dir: PathBuf,
    /// Maximum duration of each command
    pub timeout: Duration,
    /// espflash executable under test
    pub espflash: PathBuf,
    /// Baud rate for hardware tests that use the flash stub
    pub baud: Option<u32>,
    /// Serial console of the port under test
    pub console: Console,
}

impl TestRunner {
    /// Creates a new [TestRunner] instance.
    pub fn new(
        workspace: &Path,
        tests_dir: PathBuf,
        timeout_secs: u64,
        espflash: PathBuf,
        baud: Option<u32>,
        console: Console,
    ) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            tests_dir,
            timeout: Duration::from_secs(timeout_secs),
            espflash,
            baud,
            console,
        }
    }

    /// Path of the test firmware `name` that prints to the console under
    /// test.
    ///
    /// Firmware printing through `esp-println` only prints to one console:
    /// its `auto` mode switches to USB-Serial-JTAG whenever the host polls
    /// the USB port, which loses the output on UART when both are connected.
    fn app(&self, name: &str) -> String {
        match self.console {
            Console::Usb => format!("espflash/tests/data/{name}_usb"),
            Console::Uart => format!("espflash/tests/data/{name}"),
        }
    }

    fn setup_command(&self, cmd: &mut Command) {
        cmd.current_dir(&self.workspace)
            // Update checks make HIL slower and introduce an unnecessary network
            // dependency. This also exercises the global environment option.
            .env("ESPFLASH_SKIP_UPDATE_CHECK", "true");
    }

    fn spawn_and_capture_output(&self, cmd: &mut Command) -> Result<SpawnedCommand> {
        self.setup_command(cmd);
        info!("Spawning command: {cmd:?}");
        // Without a terminal on stdin, the monitor reads no keys and leaves the
        // terminal alone, also when it is killed, as in CI.
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().expect("stdout was configured as piped");
        let stderr = child.stderr.take().expect("stderr was configured as piped");

        let output = Arc::new(Mutex::new(String::new()));
        let stdout_output = Arc::clone(&output);
        let stderr_output = Arc::clone(&output);

        let stdout_handle = thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(|line| line.ok()) {
                println!("{line}");
                if let Ok(mut output) = stdout_output.lock() {
                    output.push_str(&line);
                    output.push('\n');
                }
            }
        });
        let stderr_handle = thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(|line| line.ok()) {
                eprintln!("{line}");
                if let Ok(mut output) = stderr_output.lock() {
                    output.push_str(&line);
                    output.push('\n');
                }
            }
        });

        Ok((child, output, stdout_handle, stderr_handle))
    }

    fn output_contains_all(output: &Arc<Mutex<String>>, expected: &[&str]) -> bool {
        output
            .lock()
            .map(|output| expected.iter().all(|value| output.contains(value)))
            .unwrap_or(false)
    }

    fn execute_command(
        &self,
        cmd: &mut Command,
        timeout: Duration,
        stop_after: Option<&[&str]>,
    ) -> Result<CommandOutput> {
        let (mut child, output, stdout_handle, stderr_handle) =
            self.spawn_and_capture_output(cmd)?;
        let start = Instant::now();
        let mut timed_out = false;

        let status = loop {
            // Monitors do not exit by themselves. Stop as soon as all expected
            // output arrives instead of sleeping for the whole timeout.
            if stop_after.is_some_and(|expected| Self::output_contains_all(&output, expected)) {
                let _ = child.kill();
                break child.wait()?;
            }

            if let Some(status) = child.try_wait()? {
                break status;
            }

            if start.elapsed() >= timeout {
                timed_out = true;
                log::warn!(
                    "Command timed out after {timeout:?}; terminating process {}",
                    child.id()
                );
                let _ = child.kill();
                break child.wait()?;
            }

            thread::sleep(Duration::from_millis(50));
        };

        let _ = stdout_handle.join();
        let _ = stderr_handle.join();

        let output = output
            .lock()
            .map_err(|_| "command output mutex was poisoned")?
            .clone();
        Ok(CommandOutput {
            status,
            output,
            timed_out,
        })
    }

    /// Runs a command with a timeout, returning the exit code.
    pub fn run_command_with_timeout(&self, cmd: &mut Command, timeout: Duration) -> Result<i32> {
        let result = self.execute_command(cmd, timeout, None)?;
        if result.timed_out {
            return Err(format!("Command timed out after {timeout:?}: {cmd:?}").into());
        }
        Ok(result.status.code().unwrap_or(1))
    }

    fn build_espflash(workspace: &Path) -> Result<PathBuf> {
        log::info!("Building espflash...");
        let status = Command::new("cargo")
            .current_dir(workspace)
            .args(["build", "-p", "espflash", "--release"])
            .status()?;
        if !status.success() {
            return Err(format!("espflash build failed with status: {status}").into());
        }

        let target_dir = match env::var_os("CARGO_TARGET_DIR") {
            Some(path) if Path::new(&path).is_absolute() => PathBuf::from(path),
            Some(path) => workspace.join(path),
            None => workspace.join("target"),
        };
        Ok(target_dir
            .join("release")
            .join(format!("espflash{}", env::consts::EXE_SUFFIX)))
    }

    fn create_espflash_command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.espflash);
        cmd.args(args);
        cmd
    }

    fn create_transfer_command(&self, args: &[&str]) -> Command {
        let mut cmd = self.create_espflash_command(args);
        if let Some(baud) = self.baud {
            cmd.arg("--baud").arg(baud.to_string());
        }
        cmd
    }

    /// Runs a command to completion and verifies its status and output.
    pub fn run_simple_command_test(
        &self,
        args: &[&str],
        expected_contains: Option<&[&str]>,
        timeout: Duration,
        test_name: &str,
    ) -> Result<()> {
        let cmd = self.create_espflash_command(args);
        self.run_simple_command(cmd, expected_contains, timeout, test_name)
    }

    /// Like [Self::run_simple_command_test], at the configured baud rate.
    fn run_simple_transfer_command_test(
        &self,
        args: &[&str],
        expected_contains: Option<&[&str]>,
        timeout: Duration,
        test_name: &str,
    ) -> Result<()> {
        let cmd = self.create_transfer_command(args);
        self.run_simple_command(cmd, expected_contains, timeout, test_name)
    }

    fn run_simple_command(
        &self,
        mut cmd: Command,
        expected_contains: Option<&[&str]>,
        timeout: Duration,
        test_name: &str,
    ) -> Result<()> {
        log::info!("Running {test_name} test");
        let result = self.execute_command(&mut cmd, timeout, None)?;

        if result.timed_out {
            return Err(format!("{test_name} timed out after {timeout:?}").into());
        }
        if !result.status.success() {
            return Err(format!("{test_name} failed with status {}", result.status).into());
        }
        if let Some(expected) = expected_contains {
            for value in expected {
                if !result.output.contains(value) {
                    return Err(format!("{test_name}: missing expected output: {value}").into());
                }
            }
        }

        log::info!("{test_name} test passed");
        Ok(())
    }

    /// Runs a command that must fail, and verifies its output.
    fn run_failing_command_test(
        &self,
        args: &[&str],
        expected_contains: &[&str],
        test_name: &str,
    ) -> Result<()> {
        log::info!("Running {test_name} test");
        let mut cmd = self.create_espflash_command(args);
        let result = self.execute_command(&mut cmd, self.timeout, None)?;

        if result.timed_out {
            return Err(format!("{test_name} timed out after {:?}", self.timeout).into());
        }
        if result.status.success() {
            return Err(format!("{test_name} succeeded, but should have failed").into());
        }
        for value in expected_contains {
            if !result.output.contains(value) {
                return Err(format!("{test_name}: missing expected output: {value}").into());
            }
        }

        log::info!("{test_name} test passed");
        Ok(())
    }

    /// Runs a command until all expected output is observed or the timeout
    /// expires. This is used for monitor commands which intentionally do not
    /// terminate naturally.
    pub fn run_timed_command_test(
        &self,
        args: &[&str],
        expected_contains: Option<&[&str]>,
        timeout: Duration,
        test_name: &str,
    ) -> Result<()> {
        let cmd = self.create_espflash_command(args);
        self.run_timed_command(cmd, expected_contains, timeout, test_name)
    }

    fn run_timed_transfer_command_test(
        &self,
        args: &[&str],
        expected_contains: Option<&[&str]>,
        timeout: Duration,
        test_name: &str,
    ) -> Result<()> {
        let cmd = self.create_transfer_command(args);
        self.run_timed_command(cmd, expected_contains, timeout, test_name)
    }

    fn run_timed_command(
        &self,
        mut cmd: Command,
        expected_contains: Option<&[&str]>,
        timeout: Duration,
        test_name: &str,
    ) -> Result<()> {
        log::info!("Running {test_name} test");
        let result = self.execute_command(&mut cmd, timeout, expected_contains)?;

        if let Some(expected) = expected_contains {
            for value in expected {
                if !result.output.contains(value) {
                    let reason = if result.timed_out {
                        format!("timed out after {timeout:?}")
                    } else {
                        format!("exited with status {}", result.status)
                    };
                    return Err(
                        format!("{test_name} {reason}; missing expected output: {value}").into(),
                    );
                }
            }
        } else if !result.status.success() && !result.timed_out {
            return Err(format!("{test_name} failed with status {}", result.status).into());
        }

        log::info!("{test_name} test passed");
        Ok(())
    }

    fn is_flash_empty(&self, file_path: &Path) -> Result<bool> {
        let flash_data = fs::read(file_path)?;
        Ok(Self::is_erased_flash_data(&flash_data))
    }

    fn is_erased_flash_data(data: &[u8]) -> bool {
        data.iter().all(|&byte| byte == 0xFF)
    }

    fn flash_output_file(&self) -> PathBuf {
        self.tests_dir.join("flash_content.bin")
    }

    /// Runs all tests in the test suite, optionally overriding the chip target
    pub fn run_all_tests(
        &self,
        chip_override: Option<&str>,
        sdm: bool,
        extended: bool,
    ) -> Result<()> {
        log::info!("Running all tests");

        let chip = chip_override.unwrap_or("esp32");

        if sdm {
            self.test_board_info(chip)?;
            self.test_save_image_write_bin(Some(chip))?;
            self.test_hold_in_reset()?;
            self.test_reset()?;
            self.test_list_ports(false)?;
            self.test_flash(Some(chip), false)?;
            self.test_monitor(chip)?;
        } else {
            self.test_board_info(chip)?;
            self.test_erase_flash()?;
            self.test_save_image_write_bin(Some(chip))?;
            if extended {
                self.test_erase_parts()?;
            }
            self.test_erase_region()?;
            self.test_write_bin_rom()?;
            self.test_write_bin_unaligned()?;
            self.test_hold_in_reset()?;
            self.test_reset()?;
            self.test_running_stub()?;
            self.test_list_ports(extended)?;
            self.test_checksum_md5()?;
            self.test_read_flash()?;
            self.test_flash(Some(chip), extended)?;
            if DIRECT_BOOT_CHIPS.contains(&chip) {
                self.test_direct_boot(chip)?;
            }
            if RAM_CHIPS.contains(&chip) {
                self.test_ram(chip)?;
            }
            self.test_watchdog_reset(chip)?;
            self.test_monitor(chip)?;
        }

        log::info!("All tests completed successfully");
        Ok(())
    }

    /// Runs a specific test by name, optionally overriding the chip target
    pub fn run_specific_test(
        &self,
        test_name: &str,
        chip_override: Option<&str>,
        sdm: bool,
    ) -> Result<()> {
        let chip = chip_override.unwrap_or("esp32");

        if sdm {
            return match test_name {
                "board-info" => self.test_board_info(chip),
                "flash" => self.test_flash(Some(chip), false),
                "save-image" | "write-bin" | "save-image-write-bin" => {
                    self.test_save_image_write_bin(Some(chip))
                }
                "hold-in-reset" => self.test_hold_in_reset(),
                "reset" => self.test_reset(),
                "list-ports" => self.test_list_ports(false),
                "monitor" => self.test_monitor(chip),
                _ => Err(format!("Unknown or unsupported SDM test: {test_name}").into()),
            };
        }

        match test_name {
            "board-info" => self.test_board_info(chip),
            "flash" => self.test_flash(Some(chip), false),
            "direct-boot" => self.test_direct_boot(chip),
            "ram" => self.test_ram(chip),
            "monitor" => self.test_monitor(chip),
            "watchdog-reset" => self.test_watchdog_reset(chip),
            "erase-flash" => self.test_erase_flash(),
            "erase-parts" => self.test_erase_parts(),
            "save-image" | "write-bin" | "save-image-write-bin" => {
                self.test_save_image_write_bin(Some(chip))
            }
            "erase-region" => self.test_erase_region(),
            "write-bin-rom" => self.test_write_bin_rom(),
            "write-bin-unaligned" => self.test_write_bin_unaligned(),
            "hold-in-reset" => self.test_hold_in_reset(),
            "reset" => self.test_reset(),
            "running-stub" => self.test_running_stub(),
            "checksum-md5" => self.test_checksum_md5(),
            "list-ports" => self.test_list_ports(true),
            "partition-table" | "offline" => self.test_offline_commands(chip),
            "read-flash" => self.test_read_flash(),
            _ => Err(format!("Unknown test: {test_name}").into()),
        }
    }

    // Board info test
    pub fn test_board_info(&self, chip: &str) -> Result<()> {
        self.run_simple_command_test(
            &[
                "board-info",
                "--baud",
                "115200",
                "--after",
                "hard-reset",
                "--before",
                "default-reset",
                "--confirm-port",
                "--list-all-ports",
                "--non-interactive",
            ],
            Some(&[&format!("Chip type:         {chip}")]),
            self.timeout,
            "board-info",
        )
    }

    /// Tests commands that do not require hardware and exercises image options
    /// which would otherwise make every HIL target perform another flash.
    pub fn test_offline_commands(&self, chip: &str) -> Result<()> {
        log::info!("Running extended offline command tests for {chip}");
        let partition_csv = "espflash/tests/data/partitions.csv";
        let partition_bin = self.tests_dir.join("partitions.bin");
        let partition_roundtrip = self.tests_dir.join("partitions-roundtrip.csv.bin");
        let options_image = self.tests_dir.join("options-image.bin");
        let app = self.app(chip);

        self.run_simple_command_test(
            &[
                "partition-table",
                "--to-binary",
                "--output",
                partition_bin.to_str().unwrap(),
                partition_csv,
            ],
            None,
            self.timeout,
            "partition table CSV to binary",
        )?;
        self.run_simple_command_test(
            &[
                "partition-table",
                "--to-csv",
                "--output",
                partition_roundtrip.to_str().unwrap(),
                partition_bin.to_str().unwrap(),
            ],
            None,
            self.timeout,
            "partition table binary to CSV",
        )?;
        let roundtrip = fs::read_to_string(&partition_roundtrip)?;
        for label in ["nvs", "phy_init", "factory"] {
            if !roundtrip.contains(label) {
                return Err(format!("partition table roundtrip lost partition {label}").into());
            }
        }
        self.run_simple_command_test(
            &["partition-table", partition_csv],
            Some(&["factory", "0x10000"]),
            self.timeout,
            "partition table display",
        )?;

        for value in ["1", "yes"] {
            // Run directly, as `setup_command` sets the variable to `true`.
            let output = self
                .create_espflash_command(&["partition-table", partition_csv])
                .current_dir(&self.workspace)
                .env("ESPFLASH_SKIP_UPDATE_CHECK", value)
                .output()?;
            if !output.status.success() {
                return Err(format!(
                    "ESPFLASH_SKIP_UPDATE_CHECK={value} failed with status {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
        }

        let flash_frequency = match chip {
            "esp32c2" => "30mhz",
            "esp32h2" | "esp32h21" | "esp32h4" => "24mhz",
            _ => "40mhz",
        };
        let bootloader_name = match chip {
            "esp32h4" => "esp32h4-v0.2-bootloader.bin".to_owned(),
            "esp32p4" => "esp32p4-v3-bootloader.bin".to_owned(),
            _ => format!("{chip}-bootloader.bin"),
        };
        let bootloader = self
            .workspace
            .join("espflash/resources/bootloaders")
            .join(bootloader_name);
        let mut args = vec![
            "save-image",
            "--merge",
            "--skip-padding",
            "--chip",
            chip,
            "--flash-freq",
            flash_frequency,
            "--flash-mode",
            "dio",
            "--flash-size",
            "8mb",
            "--ignore-app-descriptor",
            "--format",
            "esp-idf",
            "--bootloader",
            bootloader.to_str().unwrap(),
            "--partition-table",
            partition_csv,
            "--partition-table-offset",
            "0x8000",
            "--target-app-partition",
            "factory",
            &app,
            options_image.to_str().unwrap(),
        ];
        if matches!(
            chip,
            "esp32c2" | "esp32c6" | "esp32h2" | "esp32h21" | "esp32h4"
        ) {
            args.extend(["--mmu-page-size", "0x10000"]);
        }
        if chip == "esp32c2" {
            args.extend(["--xtal-freq", "26mhz"]);
        }
        if chip == "esp32p4" {
            args.extend(["--min-chip-rev", "3.0"]);
        }
        self.run_simple_command_test(
            &args,
            Some(&["Image successfully saved!"]),
            self.timeout,
            "save-image options",
        )?;

        Ok(())
    }

    // Flash test
    pub fn test_flash(&self, chip: Option<&str>, extended: bool) -> Result<()> {
        let chip = chip.unwrap_or("esp32");
        log::info!("Running flash test for chip: {chip}");

        let app = self.app(chip);
        let app_backtrace = self.app(&format!("{chip}_backtrace"));
        let part_table = "espflash/tests/data/partitions.csv";

        // Partition table is too big
        self.run_timed_command_test(
            &[
                "flash",
                "--no-skip",
                "--monitor",
                "--non-interactive",
                &app,
                "--flash-size",
                "2mb",
                "--partition-table",
                part_table,
            ],
            Some(&["The partition table does not fit into the flash"]),
            self.timeout,
            "partition too big",
        )?;

        // Additional tests for ESP32-C6 with manual log-format
        if chip == "esp32c6" {
            // Test with manual log-format and with auto-detected log-format
            self.test_flash_with_defmt(&self.app(&format!("{chip}_defmt")))?;
            // Backtrace test
            self.test_backtrace(&app_backtrace)?;
            // Decoding of the ESP-IDF register and stack memory dump
            // ESP-IDF prints to both consoles, so there is a single build.
            self.test_espidf_stack_dump(&format!("espflash/tests/data/{chip}_espidf_abort"))?;
        }

        // Exercise less common flash and image options on one representative
        // target without adding another flash operation to every HIL job.
        let mut standard_args = vec!["flash", "--no-skip", "--monitor", "--non-interactive"];
        if extended {
            let flash_frequency = match chip {
                "esp32c2" => "30mhz",
                "esp32h2" | "esp32h21" | "esp32h4" => "24mhz",
                _ => "40mhz",
            };
            standard_args.extend([
                "--chip",
                chip,
                "--no-verify",
                "--force",
                "--flash-freq",
                flash_frequency,
                "--flash-mode",
                "dio",
                "--erase-parts",
                "nvs",
                "--erase-data-parts",
                "nvs",
            ]);
        }
        standard_args.push(&app);
        self.run_timed_transfer_command_test(
            &standard_args,
            Some(&["Flashing has completed!", "Hello world!"]),
            self.timeout,
            "standard flashing",
        )?;

        self.run_timed_transfer_command_test(
            &[
                "flash",
                "--no-skip",
                "--monitor",
                "--non-interactive",
                "--flash-mode",
                "qio",
                &app,
            ],
            Some(&[
                "Flashing has completed!",
                "SPI Mode       : QIO",
                "Hello world!",
            ]),
            self.timeout,
            "QIO flashing",
        )?;

        // Keep default-baud flash coverage on the representative extended
        // runner.
        if extended && self.baud.is_some_and(|baud| baud != 115_200) {
            self.run_timed_command_test(
                &["flash", "--no-skip", "--monitor", "--non-interactive", &app],
                Some(&["Flashing has completed!", "Hello world!"]),
                self.timeout,
                "standard flashing with default baud rate",
            )?;
        }

        Ok(())
    }

    /// Tests the direct-boot image format: switching a device with an ESP-IDF
    /// image to direct boot and back, without erasing the flash, and
    /// `save-image` and `write-bin` with a direct-boot image.
    ///
    /// Not run in Secure Download Mode, which does not allow writing the
    /// image at `0x0`.
    pub fn test_direct_boot(&self, chip: &str) -> Result<()> {
        if !DIRECT_BOOT_CHIPS.contains(&chip) {
            return Err(format!("No direct-boot test firmware for {chip}").into());
        }
        log::info!("Running direct-boot test for chip: {chip}");

        let app = self.app(&format!("{chip}_direct_boot"));
        let idf_app = self.app(chip);
        let app_bin = self.tests_dir.join("app.bin");

        // Both fail before connecting to the device, so a port selection prompt
        // can't block them.
        self.run_failing_command_test(
            &["flash", "--format", "esp-idf", &app],
            &["The `esp-idf` image format was requested"],
            "direct-boot image format mismatch",
        )?;
        self.run_failing_command_test(
            &[
                "flash",
                "--partition-table",
                "espflash/tests/data/partitions.csv",
                &app,
            ],
            // miette wraps the message at 80 columns
            &["`--partition-table` is only supported"],
            "direct-boot ESP-IDF arguments",
        )?;

        // The format is detected from the ELF. The device still holds the
        // ESP-IDF image of the previous tests.
        self.run_timed_transfer_command_test(
            &["flash", "--no-skip", "--monitor", "--non-interactive", &app],
            Some(&["Flashing has completed!", "Hello from direct boot!"]),
            self.timeout,
            "direct-boot flashing over ESP-IDF",
        )?;

        // Erase the start of the image, so only the written binary can boot.
        self.run_simple_transfer_command_test(
            &["erase-region", "0x0", "0x1000"],
            Some(&["Erasing region at"]),
            self.timeout,
            "erase direct-boot header",
        )?;
        self.run_simple_command_test(
            &[
                "save-image",
                "--chip",
                chip,
                &app,
                app_bin.to_str().unwrap(),
            ],
            Some(&["Image successfully saved!"]),
            self.timeout,
            "direct-boot save-image",
        )?;
        self.run_timed_transfer_command_test(
            &[
                "write-bin",
                "--monitor",
                "0x0",
                app_bin.to_str().unwrap(),
                "--non-interactive",
            ],
            Some(&["Hello from direct boot!"]),
            self.timeout,
            "direct-boot write-bin and monitor",
        )?;

        // The ESP-IDF bootloader replaces the direct-boot image header.
        self.run_timed_transfer_command_test(
            &["flash", "--monitor", "--non-interactive", &idf_app],
            Some(&["Flashing has completed!", "Hello world!"]),
            self.timeout,
            "ESP-IDF flashing over direct-boot",
        )?;

        Ok(())
    }

    /// Tests `flash --ram` with the flash stub and with the ROM loader.
    ///
    /// The firmware has to run from RAM without the monitor resetting the
    /// device into the application in flash. It doesn't configure the console,
    /// so its output only arrives at the monitor's baud rate if the UART is
    /// left at that rate. Its `.text` and `.blob` segments are not multiples
    /// of 4 bytes long, and it checks the content of `.blob`.
    pub fn test_ram(&self, chip: &str) -> Result<()> {
        if !RAM_CHIPS.contains(&chip) {
            return Err(format!("No `flash --ram` test firmware for {chip}").into());
        }
        log::info!("Running flash --ram test for chip: {chip}");

        let app = self.app(&format!("{chip}_ram"));
        // The first lines can arrive before the monitor changes the baud rate
        // of the port, so wait for the third one
        let expected = ["Hello from RAM! #3 blob=ok"];
        for loader in [None, Some("--no-stub")] {
            let mut args = vec!["flash", "--ram", "--monitor", "--non-interactive"];
            args.extend(loader);
            args.push(&app);
            self.run_timed_transfer_command_test(
                &args,
                Some(&expected),
                self.timeout,
                &args[..args.len() - 1].join(" "),
            )?;
        }
        Ok(())
    }

    /// Tests that the app starts after `--after watchdog-reset`, which resets
    /// with the RTC watchdog, or with a hard reset on ESP32, ESP32-C6,
    /// ESP32-H2, ESP32-H21 and ESP32-H4.
    ///
    /// Not run in Secure Download Mode, where the ROM reboots into download
    /// mode after flashing and only the monitor's own reset starts the app.
    pub fn test_watchdog_reset(&self, chip: &str) -> Result<()> {
        let app = self.app(chip);
        // `--no-reset` keeps the monitor from resetting the device itself.
        self.run_timed_transfer_command_test(
            &[
                "flash",
                "--after",
                "watchdog-reset",
                "--monitor",
                "--non-interactive",
                "--no-reset",
                &app,
            ],
            Some(&["Flashing has completed!", "Hello world!"]),
            self.timeout,
            "watchdog reset after flashing",
        )?;
        Ok(())
    }

    fn test_flash_with_defmt(&self, app_defmt: &str) -> Result<()> {
        // Test with manual log-format
        self.run_timed_transfer_command_test(
            &[
                "flash",
                "--no-skip",
                "--monitor",
                "--non-interactive",
                app_defmt,
                "--log-format",
                "defmt",
                "--output-format",
                "full",
            ],
            Some(&["Flashing has completed!", "Hello world!"]),
            self.timeout,
            "defmt manual log-format",
        )?;

        // Test with auto-detected log-format
        self.run_timed_transfer_command_test(
            &[
                "flash",
                "--no-skip",
                "--monitor",
                "--non-interactive",
                app_defmt,
            ],
            Some(&["Flashing has completed!", "Hello world!"]),
            self.timeout,
            "defmt auto-detected log-format",
        )?;

        Ok(())
    }

    fn test_backtrace(&self, app_backtrace: &str) -> Result<()> {
        // Test flashing with backtrace
        self.run_timed_transfer_command_test(
            &[
                "flash",
                "--no-skip",
                "--monitor",
                "--non-interactive",
                "--all-addresses",
                app_backtrace,
            ],
            Some(&[
                "0x42010252",
                "main",
                "esp32c6_backtrace/src/bin/main.rs:",
                "0x4201021a",
                "hal_main",
            ]),
            self.timeout,
            "backtrace test",
        )?;

        Ok(())
    }

    fn test_espidf_stack_dump(&self, app_espidf_abort: &str) -> Result<()> {
        // The app calls `abort()` from `app_main`. The ESP-IDF panic handler
        // then prints a register dump and the raw stack memory, which the
        // monitor unwinds into a backtrace using the `.debug_frame` of the
        // ELF (an ESP-IDF build has no `.eh_frame`).
        self.run_timed_transfer_command_test(
            &[
                "flash",
                "--no-skip",
                "--monitor",
                "--non-interactive",
                "--unwind-tables",
                "debug-frame",
                app_espidf_abort,
            ],
            Some(&[
                "abort() was called",
                "Backtrace (decoded from the stack dump):",
                "panic_abort",
                "esp_system_abort",
                "app_main",
                "hello_world_main.c:",
                "main_task",
            ]),
            self.timeout,
            "ESP-IDF stack dump test",
        )?;

        Ok(())
    }

    /// Tests listing available ports
    pub fn test_list_ports(&self, extended: bool) -> Result<()> {
        log::info!("Running list-ports test");
        let mut cmd = self.create_espflash_command(&["list-ports"]);
        let result = self.execute_command(&mut cmd, self.timeout, None)?;
        if result.timed_out || !result.status.success() {
            return Err(format!("list-ports failed with status {}", result.status).into());
        }

        let accept_output = result.output.contains("Silicon Labs")
            || result.output.contains("FTDI")
            || result.output.contains("Espressif")
            || result.output.contains("303A:"); // Espressif USB VID
        if !accept_output {
            return Err("list-ports did not include the connected Espressif device".into());
        }

        if extended {
            self.run_simple_command_test(
                &["list-ports", "--list-all-ports", "--name-only"],
                Some(&["/dev/"]),
                self.timeout,
                "list-ports all names",
            )?;
        }

        log::info!("list-ports test passed and output verified");
        Ok(())
    }

    /// Tests erasing the flash memory
    pub fn test_erase_flash(&self) -> Result<()> {
        log::info!("Running erase-flash test");
        let flash_output = self.flash_output_file();

        self.run_simple_transfer_command_test(
            &["erase-flash"],
            Some(&["Flash has been erased!"]),
            self.timeout,
            "erase-flash",
        )?;

        // Read a portion of the flash to verify it's erased
        self.run_simple_transfer_command_test(
            &["read-flash", "0", "0x4000", flash_output.to_str().unwrap()],
            Some(&["Flash content successfully read"]),
            self.timeout,
            "read after erase",
        )?;

        // Verify the flash is empty (all 0xFF)
        if let Ok(is_empty) = self.is_flash_empty(&flash_output) {
            if !is_empty {
                return Err("Flash is not empty after erase-flash command".into());
            }
        } else {
            return Err("Failed to check if flash is empty".into());
        }

        log::info!("erase-flash test passed");
        Ok(())
    }

    /// Tests erasing a specific region of the flash memory
    pub fn test_erase_region(&self) -> Result<()> {
        log::info!("Running erase-region test");
        let flash_output = self.flash_output_file();

        // Test unaligned address (not multiple of 4096)
        let mut cmd = self.create_espflash_command(&["erase-region", "0x1001", "0x1000"]);
        let exit_code = self.run_command_with_timeout(&mut cmd, self.timeout)?;
        if exit_code == 0 {
            return Err("Unaligned address erase should have failed but succeeded".into());
        }

        // Test unaligned size (not multiple of 4096)
        let mut cmd = self.create_espflash_command(&["erase-region", "0x1000", "0x1001"]);
        let exit_code = self.run_command_with_timeout(&mut cmd, self.timeout)?;
        if exit_code == 0 {
            return Err("Unaligned size erase should have failed but succeeded".into());
        }

        // Valid erase - should succeed
        self.run_simple_transfer_command_test(
            &["erase-region", "0x1000", "0x1000"],
            Some(&["Erasing region at"]),
            self.timeout,
            "erase-region valid",
        )?;

        // Read the region to verify it was erased
        self.run_simple_transfer_command_test(
            &[
                "read-flash",
                "0x1000",
                "0x2000",
                flash_output.to_str().unwrap(),
            ],
            Some(&["Flash content successfully read"]),
            self.timeout,
            "read after erase-region",
        )?;

        // Check flash contents - first part should be erased
        if let Ok(flash_data) = fs::read(&flash_output) {
            let (Some(first_part), Some(second_part)) =
                (flash_data.get(..0x1000), flash_data.get(0x1000..0x2000))
            else {
                return Err(format!(
                    "Read {:#x} bytes after erase-region instead of 0x2000",
                    flash_data.len()
                )
                .into());
            };

            // First 0x1000 bytes should be 0xFF (erased)
            if !Self::is_erased_flash_data(first_part) {
                return Err("First 0x1000 bytes should be empty (0xFF)".into());
            }

            // Next 0x1000 bytes should contain some non-erased bytes
            if Self::is_erased_flash_data(second_part) {
                return Err("Next 0x1000 bytes should contain some non-erased bytes".into());
            }
        } else {
            return Err("Failed to read flash_content.bin file".into());
        }

        // A region crossing the end of the flash must be rejected: flash chips
        // wrap addresses around, so erasing it would erase sector 0 as well.
        let sector0 = self.tests_dir.join("sector0.bin");
        self.run_simple_command_test(
            &["read-flash", "0x0", "0x1000", sector0.to_str().unwrap()],
            Some(&["Flash content successfully read"]),
            self.timeout,
            "read sector 0",
        )?;
        let last_sector = format!("{:#x}", self.flash_size()? - 0x1000);
        let mut cmd = self.create_espflash_command(&["erase-region", &last_sector, "0x2000"]);
        if self.run_command_with_timeout(&mut cmd, self.timeout)? == 0 {
            return Err("Erasing past the end of the flash should have failed".into());
        }
        self.run_simple_command_test(
            &[
                "read-flash",
                "0x0",
                "0x1000",
                flash_output.to_str().unwrap(),
            ],
            Some(&["Flash content successfully read"]),
            self.timeout,
            "read sector 0 after erasing past the end",
        )?;
        if fs::read(&sector0)? != fs::read(&flash_output)? {
            return Err("Erasing past the end of the flash changed sector 0".into());
        }

        log::info!("erase-region test passed");
        Ok(())
    }

    /// Size in bytes of the flash of the device under test.
    fn flash_size(&self) -> Result<u32> {
        let mut cmd = self.create_espflash_command(&["board-info"]);
        let result = self.execute_command(&mut cmd, self.timeout, None)?;
        if result.timed_out || !result.status.success() {
            return Err(format!("board-info failed with status {}", result.status).into());
        }

        let size = result
            .output
            .lines()
            .find_map(|line| line.strip_prefix("Flash size:"))
            .ok_or("board-info did not print the flash size")?
            .trim();
        let megabytes: u32 = size
            .strip_suffix("MB")
            .and_then(|megabytes| megabytes.parse().ok())
            .ok_or_else(|| format!("Unexpected flash size: {size}"))?;
        Ok(megabytes * 1024 * 1024)
    }

    /// Tests erasing a named partition and verifies the resulting bytes.
    pub fn test_erase_parts(&self) -> Result<()> {
        log::info!("Running erase-parts test");
        let pattern_file = self.tests_dir.join("partition-pattern.bin");
        let flash_output = self.flash_output_file();
        let pattern = vec![0x5a; 256];
        fs::write(&pattern_file, &pattern)?;

        self.run_simple_transfer_command_test(
            &["write-bin", "0x9000", pattern_file.to_str().unwrap()],
            Some(&["Binary successfully written to flash!"]),
            self.timeout,
            "populate partition",
        )?;
        self.run_simple_transfer_command_test(
            &[
                "erase-parts",
                "nvs",
                "--partition-table",
                "espflash/tests/data/partitions.csv",
            ],
            Some(&["Specified partitions successfully erased!"]),
            self.timeout,
            "erase named partition",
        )?;
        self.run_simple_transfer_command_test(
            &[
                "read-flash",
                "0x9000",
                "0x100",
                flash_output.to_str().unwrap(),
            ],
            Some(&["Flash content successfully read"]),
            self.timeout,
            "read erased partition",
        )?;

        if !self.is_flash_empty(&flash_output)? {
            return Err("named partition was not erased".into());
        }
        Ok(())
    }

    /// Tests writing at an address that is not sector-aligned, with the stub
    /// and with the ROM loader. Writing erases whole sectors, so the bytes
    /// before the address in its sector are erased, which espflash warns
    /// about.
    pub fn test_write_bin_unaligned(&self) -> Result<()> {
        log::info!("Running unaligned write-bin test");
        let fill_file = self.tests_dir.join("unaligned-fill.bin");
        let data_file = self.tests_dir.join("unaligned-data.bin");
        let flash_output = self.flash_output_file();
        fs::write(&fill_file, vec![0x5a; 0x2000])?;
        fs::write(&data_file, vec![0xa5; 0x200])?;

        // The data crosses from the sector at 0x9000 into the one at 0xa000,
        // and both are erased
        let mut expected = vec![0xff; 0x2000];
        expected[0xf00..0x1100].fill(0xa5);

        for (loader, loader_args) in [("stub", &[][..]), ("ROM bootloader", &["--no-stub"][..])] {
            self.run_simple_command_test(
                &["write-bin", "0x9000", fill_file.to_str().unwrap()],
                Some(&["Binary successfully written to flash!"]),
                self.timeout,
                "fill unaligned write-bin test region",
            )?;

            let mut args = vec!["write-bin", "0x9f00", data_file.to_str().unwrap()];
            args.extend(loader_args);
            self.run_simple_command_test(
                &args,
                Some(&[
                    "Flash address 0x00009f00 is not aligned to a 0x1000 byte flash sector, so the 0xf00 bytes before it will be erased",
                    "Binary successfully written to flash!",
                ]),
                self.timeout,
                &format!("unaligned write-bin with {loader}"),
            )?;

            self.run_simple_command_test(
                &[
                    "read-flash",
                    "0x9000",
                    "0x2000",
                    flash_output.to_str().unwrap(),
                ],
                Some(&["Flash content successfully read"]),
                self.timeout,
                "read unaligned write-bin test region",
            )?;
            if fs::read(&flash_output)? != expected {
                return Err(
                    format!("Unaligned write-bin with {loader}: content does not match").into(),
                );
            }
        }

        log::info!("unaligned write-bin test passed");
        Ok(())
    }

    /// Tests writing a binary with the ROM loader. Its size is not a multiple
    /// of the flash sector size, which the ESP32-S3 ROM fails at FLASH_END.
    pub fn test_write_bin_rom(&self) -> Result<()> {
        log::info!("Running ROM write-bin test");
        let pattern_file = self.tests_dir.join("rom-pattern.bin");
        let flash_output = self.flash_output_file();
        let pattern: Vec<u8> = (0..0x1400u32).map(|i| (i % 251) as u8).collect();
        fs::write(&pattern_file, &pattern)?;

        self.run_simple_command_test(
            &["erase-region", "0x9000", "0x2000"],
            Some(&["Erasing region at"]),
            self.timeout,
            "erase ROM write-bin test region",
        )?;
        self.run_simple_command_test(
            &[
                "write-bin",
                "--no-stub",
                "0x9000",
                pattern_file.to_str().unwrap(),
            ],
            Some(&["Binary successfully written to flash!"]),
            self.timeout,
            "write-bin with ROM bootloader",
        )?;
        self.run_simple_command_test(
            &[
                "read-flash",
                "0x9000",
                "0x1400",
                flash_output.to_str().unwrap(),
            ],
            Some(&["Flash content successfully read"]),
            self.timeout,
            "read ROM write-bin test region",
        )?;

        if fs::read(&flash_output)? != pattern {
            return Err("ROM write-bin content does not match".into());
        }

        log::info!("ROM write-bin test passed");
        Ok(())
    }

    /// Tests reading the flash memory
    pub fn test_read_flash(&self) -> Result<()> {
        log::info!("Running read-flash test");
        let flash_output = self.flash_output_file();
        let pattern_file = self.tests_dir.join("pattern.bin");

        // Create a pattern to write to flash. Its period of 251 bytes makes
        // every 64-byte block of a ROM read differ, so that reading a block
        // from the wrong offset is detected.
        let known_pattern: Vec<u8> = (0..0x200u32).map(|i| (i % 251) as u8).collect();

        // Write the pattern to a file
        fs::write(&pattern_file, &known_pattern)?;

        // Ensure the test region can be programmed regardless of the current
        // flash contents.
        self.run_simple_transfer_command_test(
            &["erase-region", "0x0", "0x1000"],
            Some(&["Erasing region at"]),
            self.timeout,
            "erase read-flash test region",
        )?;

        // Write the pattern to the flash
        self.run_simple_transfer_command_test(
            &["write-bin", "0x0", pattern_file.to_str().unwrap()],
            Some(&["Binary successfully written to flash!"]),
            self.timeout,
            "write pattern",
        )?;

        // Test reading various lengths, including several ROM read blocks
        for &len in &[2, 5, 10, 26, 0x200] {
            log::info!("Testing read-flash with length: {len}");

            // Test normal read
            self.run_simple_transfer_command_test(
                &[
                    "read-flash",
                    "--block-size",
                    "0x400",
                    "--max-in-flight",
                    "4",
                    "0x0",
                    &len.to_string(),
                    flash_output.to_str().unwrap(),
                ],
                Some(&["Flash content successfully read and written to"]),
                self.timeout,
                &format!("read {len} bytes"),
            )?;

            // Verify the read data matches the expected pattern
            if let Ok(read_data) = fs::read(&flash_output) {
                let expected = &known_pattern[..len as usize];
                if read_data.get(..len as usize) != Some(expected) {
                    return Err(format!(
                        "Verification failed for length {len}: content does not match"
                    )
                    .into());
                }
            } else {
                return Err(format!("Failed to read flash_content.bin for length {len}").into());
            }

            // Test ROM read (--no-stub option)
            self.run_simple_command_test(
                &[
                    "read-flash",
                    "--no-stub",
                    "--block-size",
                    "0x400",
                    "--max-in-flight",
                    "4",
                    "0x0",
                    &len.to_string(),
                    flash_output.to_str().unwrap(),
                ],
                Some(&["Flash content successfully read and written to"]),
                self.timeout,
                &format!("read {len} bytes with ROM bootloader"),
            )?;

            // Verify the ROM read data matches the expected pattern
            if let Ok(read_data) = fs::read(&flash_output) {
                let expected = &known_pattern[..len as usize];
                if read_data.get(..len as usize) != Some(expected) {
                    return Err(format!(
                        "ROM read verification failed for length {len}: content does not match"
                    )
                    .into());
                }
            } else {
                return Err(
                    format!("Failed to read flash_content.bin for ROM read length {len}").into(),
                );
            }
        }

        log::info!("read-flash test passed");
        Ok(())
    }

    /// Tests saving an image to the flash memory
    pub fn test_save_image_write_bin(&self, chip: Option<&str>) -> Result<()> {
        let chip = chip.unwrap_or("esp32");
        log::info!("Running save-image and write-bin test for chip: {chip}");

        let app = self.app(chip);
        let app_bin = self.tests_dir.join("app.bin");

        // Test the `--merge` option
        let mut args = vec![
            "save-image",
            "--merge",
            // Required for SDM HIL tests
            "--skip-padding",
            "--chip",
            chip,
            &app,
            app_bin.to_str().unwrap(),
        ];

        // Add chip-specific options.
        if chip == "esp32c2" {
            args.extend(["-x", "26mhz"]);
        }
        if chip == "esp32p4" {
            args.extend(["--min-chip-rev", "3.0"]);
        }

        // Save image
        self.run_simple_command_test(
            &args,
            Some(&["Image successfully saved!"]),
            self.timeout,
            "save-image",
        )?;

        // Write the image and monitor
        self.run_timed_transfer_command_test(
            &[
                "write-bin",
                "--monitor",
                "0x0",
                app_bin.to_str().unwrap(),
                "--non-interactive",
            ],
            Some(&["Hello world!"]),
            self.timeout,
            "write-bin and monitor",
        )?;

        // Only save the app image
        let mut args = vec![
            "save-image",
            "--chip",
            chip,
            &app,
            app_bin.to_str().unwrap(),
        ];

        // Add chip-specific options.
        if chip == "esp32c2" {
            args.extend(["-x", "26mhz"]);
        }
        if chip == "esp32p4" {
            args.extend(["--min-chip-rev", "3.0"]);
        }

        // Save image
        self.run_simple_command_test(
            &args,
            Some(&["Image successfully saved!"]),
            self.timeout,
            "save-image",
        )?;

        // Write the image and monitor
        self.run_timed_transfer_command_test(
            &[
                "write-bin",
                "--no-skip",
                "--monitor",
                "0x10000",
                app_bin.to_str().unwrap(),
                "--non-interactive",
            ],
            Some(&["Hello world!"]),
            self.timeout,
            "write-bin and monitor",
        )?;

        // Additional regression test for ESP32-C6
        if chip == "esp32c6" {
            self.test_esp32c6_regression(&app_bin)?;
            self.test_write_bin_backtrace(chip)?;
        }

        log::info!("save-image test passed");
        Ok(())
    }

    /// Tests that `write-bin --monitor` resolves addresses with the ELF given
    /// with `--elf`
    fn test_write_bin_backtrace(&self, chip: &str) -> Result<()> {
        let app_backtrace = self.app(&format!("{chip}_backtrace"));
        let backtrace_bin = self.tests_dir.join("backtrace.bin");

        self.run_simple_command_test(
            &[
                "save-image",
                "--merge",
                "--skip-padding",
                "--chip",
                chip,
                &app_backtrace,
                backtrace_bin.to_str().unwrap(),
            ],
            Some(&["Image successfully saved!"]),
            self.timeout,
            "save-image backtrace",
        )?;

        self.run_timed_transfer_command_test(
            &[
                "write-bin",
                "--no-skip",
                "--monitor",
                "--non-interactive",
                "--all-addresses",
                "--elf",
                &app_backtrace,
                "0x0",
                backtrace_bin.to_str().unwrap(),
            ],
            Some(&["0x42010252", "main", "esp32c6_backtrace/src/bin/main.rs:"]),
            self.timeout,
            "write-bin backtrace",
        )?;

        Ok(())
    }

    /// Tests the ESP32-C6 regression case
    fn test_esp32c6_regression(&self, app_bin: &Path) -> Result<()> {
        log::info!("Running ESP32-C6 regression test");

        let app = "espflash/tests/data/esp_idf_firmware_c6.elf";

        // Save image with ESP32-C6 regression test case
        self.run_simple_command_test(
            &[
                "save-image",
                "--merge",
                "--chip",
                "esp32c6",
                app,
                app_bin.to_str().unwrap(),
            ],
            Some(&["Image successfully saved!"]),
            self.timeout,
            "save-image C6 regression",
        )?;

        // Check that app descriptor is in the correct position
        if let Ok(bin_data) = fs::read(app_bin) {
            if bin_data.len() >= 0x10024 {
                let app_descriptor_offset = 0x10020;
                // Check for magic word 0xABCD5432 (in little-endian format)
                let expected_magic = [0x32, 0x54, 0xCD, 0xAB];

                if bin_data[app_descriptor_offset..app_descriptor_offset + 4] != expected_magic {
                    return Err("App descriptor magic word is not correct".into());
                }
            } else {
                return Err("Binary file is too small to contain app descriptor".into());
            }
        } else {
            return Err("Failed to read app.bin file".into());
        }

        log::info!("ESP32-C6 regression test passed");
        Ok(())
    }

    /// Tests the MD5 checksum command
    pub fn test_checksum_md5(&self) -> Result<()> {
        log::info!("Running checksum-md5 test");

        // Erase only the checked sector: erasing the whole flash takes over
        // 20 s on some chips, and `test_erase_flash` already covers it.
        self.run_simple_transfer_command_test(
            &["erase-region", "0x1000", "0x1000"],
            Some(&["Erasing region at"]),
            self.timeout,
            "erase-region for checksum",
        )?;

        // Then check the MD5 checksum of a region
        self.run_simple_transfer_command_test(
            &["checksum-md5", "0x1000", "0x100"],
            Some(&["0x827f263ef9fb63d05499d14fcef32f60"]),
            self.timeout,
            "checksum-md5",
        )?;

        log::info!("checksum-md5 test passed");
        Ok(())
    }

    /// Tests the monitor command
    pub fn test_monitor(&self, chip: &str) -> Result<()> {
        let app = self.app(chip);
        self.run_timed_command_test(
            &[
                "monitor",
                "--non-interactive",
                "--monitor-baud",
                "115200",
                "--log-format",
                "serial",
                "--elf",
                &app,
                "--no-addresses",
            ],
            Some(&["Hello world!"]),
            self.timeout,
            "monitor",
        )?;
        Ok(())
    }

    /// Tests resetting the target device
    pub fn test_reset(&self) -> Result<()> {
        self.run_simple_command_test(
            &["reset"],
            Some(&["Resetting target device"]),
            self.timeout,
            "reset",
        )?;
        Ok(())
    }

    /// Tests holding the target device in reset
    pub fn test_hold_in_reset(&self) -> Result<()> {
        self.run_simple_command_test(
            &["hold-in-reset"],
            Some(&["Leaving target device in the ROM bootloader"]),
            self.timeout,
            "hold-in-reset",
        )?;
        Ok(())
    }

    /// Tests connecting without a reset to a flash stub that is still running,
    /// which only answers the stub protocol, with and without `--no-stub`.
    ///
    /// The stub keeps the baud rate it was left at, so all steps use 115200.
    pub fn test_running_stub(&self) -> Result<()> {
        let result = self.connect_to_running_stub();
        // Also after a failure, don't leave the device in the stub for the
        // next job on this board: resets that don't sample the strapping pins
        // again, e.g. over JTAG, keep it in download mode.
        let reset = self.test_reset();
        result.and(reset)
    }

    fn connect_to_running_stub(&self) -> Result<()> {
        self.run_simple_command_test(
            &[
                "board-info",
                "--baud",
                "115200",
                "--after",
                "no-reset-no-stub",
            ],
            Some(&["Staying in flasher stub"]),
            self.timeout,
            "leave the flash stub running",
        )?;
        self.run_simple_command_test(
            &[
                "board-info",
                "--baud",
                "115200",
                "--before",
                "no-reset",
                "--after",
                "no-reset-no-stub",
            ],
            Some(&["The flash stub is already running, no upload is necessary"]),
            self.timeout,
            "connect to the running flash stub",
        )?;
        let flash_output = self.flash_output_file();
        self.run_simple_command_test(
            &[
                "read-flash",
                "--baud",
                "115200",
                "--before",
                "no-reset",
                "--no-stub",
                "0x0",
                "0x200",
                flash_output.to_str().unwrap(),
            ],
            Some(&[
                "The flash stub is already running, using it instead of the ROM loader",
                "Flash content successfully read and written to",
            ]),
            self.timeout,
            "read flash through the running flash stub with --no-stub",
        )?;
        Ok(())
    }
}

/// Runs the tests based on the provided arguments
pub fn run_tests(workspace: &Path, args: RunTestsArgs) -> Result<()> {
    log::info!("Running espflash tests");

    // Dropping `temp_dir` deletes the directory.
    // Keep it until the end of the function.
    let temp_dir = TempDir::with_prefix("espflash_tests_")?;
    let tests_dir = temp_dir.path().to_path_buf();
    log::info!("Using temporary tests directory: {}", tests_dir.display());
    // Build once and invoke the resulting executable directly. Running `cargo
    // run` for every assertion used to add overhead and could orphan espflash
    // when the cargo process was killed at a monitor timeout.
    let espflash = if let Some(espflash) = args.espflash {
        if espflash.is_absolute() || espflash.components().count() == 1 {
            espflash
        } else {
            workspace.join(espflash)
        }
    } else if args.build_espflash {
        TestRunner::build_espflash(workspace)?
    } else {
        PathBuf::from("espflash")
    };
    let console = args.console.unwrap_or_else(Console::detect);
    log::info!("Testing firmware printing to {console:?}");
    let test_runner = TestRunner::new(
        workspace,
        tests_dir,
        args.timeout,
        espflash,
        args.baud,
        console,
    );

    let chip = args.chip.as_deref().unwrap_or("esp32");
    if !workspace.join(test_runner.app(chip)).exists() {
        return Err(format!("No test firmware for {chip} printing to {console:?}").into());
    }

    match args.test.as_str() {
        "all" => {
            if let Err(e) = test_runner.run_all_tests(args.chip.as_deref(), args.sdm, args.extended)
            {
                log::error!("Test suite failed: {e}");
                return Err(e);
            }
        }
        specific_test => {
            if let Err(e) =
                test_runner.run_specific_test(specific_test, args.chip.as_deref(), args.sdm)
            {
                log::error!("Test '{specific_test}' failed: {e}");
                return Err(e);
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runner() -> TestRunner {
        let workspace = env::current_dir().unwrap();
        TestRunner::new(
            &workspace,
            workspace.join("espflash/tests"),
            1,
            PathBuf::from("espflash"),
            None,
            Console::Uart,
        )
    }

    #[cfg(unix)]
    #[test]
    fn command_timeout_really_terminates_process() {
        let runner = runner();
        let mut command = Command::new("sh");
        // Use a shell builtin loop so killing the shell closes its output
        // pipes; a spawned `sleep` process would inherit those pipes
        // and make the reader threads wait for an unrelated descendant.
        command.args(["-c", "while :; do :; done"]);
        let start = Instant::now();
        let result = runner
            .execute_command(&mut command, Duration::from_millis(100), None)
            .unwrap();

        assert!(result.timed_out);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn expected_output_does_not_hide_a_failed_command() {
        let mut runner = runner();
        runner.espflash = PathBuf::from("sh");
        let result = runner.run_simple_command_test(
            &["-c", "echo expected; exit 1"],
            Some(&["expected"]),
            Duration::from_secs(1),
            "failure",
        );

        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn expected_output_stops_long_running_command_early() {
        let runner = runner();
        let mut command = Command::new("sh");
        command.args(["-c", "echo ready; while :; do :; done"]);
        let start = Instant::now();
        let result = runner
            .execute_command(&mut command, Duration::from_secs(2), Some(&["ready"]))
            .unwrap();

        assert!(!result.timed_out);
        assert!(result.output.contains("ready"));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn configured_baud_only_applies_to_transfer_commands() {
        let mut runner = runner();
        runner.baud = Some(921_600);

        let transfer = runner.create_transfer_command(&["flash", "app"]);
        let transfer_args: Vec<_> = transfer
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(transfer_args, ["flash", "app", "--baud", "921600"]);

        let regular = runner.create_espflash_command(&["reset"]);
        let regular_args: Vec<_> = regular
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(regular_args, ["reset"]);
    }

    #[test]
    fn firmware_follows_console() {
        let mut runner = runner();
        assert_eq!(runner.app("esp32c6"), "espflash/tests/data/esp32c6");

        runner.console = Console::Usb;
        assert_eq!(
            runner.app("esp32c6_defmt"),
            "espflash/tests/data/esp32c6_defmt_usb"
        );
    }
}
