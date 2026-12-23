use plugin_disk_common::{Error, Kind, Request, Runner, Ui};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const RENDERER: &str = "/usr/libexec/grub-menu-from-bls";
const NO_RENDERER: i32 = 3;
const TARGET_ROOT: &str = "/run/buildc-disk";
const OCI_LAYOUT: &str = "/var/tmp/buildc-disk-oci";
const RAW: &str = "disk.raw.part";
const GIB: u64 = 1 << 30;
const SMALLEST_GIB: u64 = 20;

/// For a raw disk, `raw` and `part` name the same file.
#[derive(Clone)]
pub(crate) struct Changes {
    raw: PathBuf,
    part: PathBuf,
    container: &'static str,
}

impl Changes {
    pub(crate) fn of(request: &Request) -> Self {
        let dir = request.out_dir();
        Self {
            raw: dir.join(RAW),
            part: dir.join(format!("disk.{}.part", request.kind.name())),
            container: container(),
        }
    }

    pub(crate) fn undo(&self) {
        // The partial disk goes first because the cleanup ends at the plugin library's cancel limit.
        // The open raw file keeps its inode allocated until the loop devices are detached.
        // No other file can then take its inode number.
        let raw = match fs::File::open(&self.raw) {
            Ok(raw) => Some(raw),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                eprintln!(
                    "disk: could not open {} to find its loop devices: {err}",
                    self.raw.display()
                );
                None
            }
        };
        let backing = raw
            .as_ref()
            .and_then(|raw| raw.metadata().ok())
            .map(|raw| (raw.ino(), raw.dev()));
        for partial in [&self.raw, &self.part] {
            report_removal(partial, fs::remove_file(partial));
        }
        match plugin_disk_common::image_store() {
            Ok(store) => {
                let removal = store_podman(&store)
                    .args(["rm", "--force", "--ignore", "--time", "0", self.container])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .spawn();
                match removal {
                    Ok(child) => removed_in_time(child, self.container),
                    Err(err) => {
                        eprintln!("disk: podman rm {} did not start: {err}", self.container)
                    }
                }
            }
            Err(err) => eprintln!("disk: {} may still run: {err}", self.container),
        }
        let boot = Path::new(TARGET_ROOT).join("boot");
        let mounted = Command::new("mountpoint")
            .arg("-q")
            .arg(&boot)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status();
        match mounted {
            Ok(status) if status.success() => {
                report(Runner::undo(Command::new("umount").arg(&boot)))
            }
            Ok(_) => {}
            Err(err) => eprintln!(
                "disk: {} may still be mounted because mountpoint did not start: {err}",
                boot.display()
            ),
        }
        // bootc can attach a loop device until its container is removed.
        // The devices are therefore listed only after the removal.
        if let Some(backing) = backing {
            for device in attached_to(backing) {
                report(Runner::undo(Command::new("losetup").arg("-d").arg(&device)));
            }
        }
        drop(raw);
        report_removal(Path::new(OCI_LAYOUT), fs::remove_dir_all(OCI_LAYOUT));
    }
}

/// The container removal waits at most this long. The rest of the undo then finishes inside the plugin library's cancel limit.
const REMOVAL: Duration = Duration::from_secs(30);

fn removed_in_time(mut child: Child, container: &str) {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return,
            Ok(Some(status)) => {
                return eprintln!("disk: podman rm {container} failed with {status}")
            }
            Ok(None) if started.elapsed() < REMOVAL => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Ok(None) => {
                if let Err(err) = child.kill().and_then(|()| child.wait().map(drop)) {
                    eprintln!("disk: could not stop podman rm {container}: {err}");
                }
                return eprintln!("disk: podman rm {container} did not end within {REMOVAL:?}");
            }
            Err(err) => return eprintln!("disk: could not wait for podman rm {container}: {err}"),
        }
    }
}

/// The install container name is unique per run because two disk builds can share one image store. The process ID cannot tell two runs apart because the program is process 1 in each plugin container.
fn container() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let id = fs::read_to_string("/proc/sys/kernel/random/uuid")
            .map(|id| id.trim().to_string())
            .unwrap_or_else(|_| {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                now.as_nanos().to_string()
            });
        format!("buildc-disk-{id}")
    })
}

fn report(undone: Result<(), Error>) {
    if let Err(err) = undone {
        eprintln!("disk: {err}");
    }
}

fn attached_to(backing: (u64, u64)) -> Vec<String> {
    let listed = Command::new("losetup")
        .args([
            "--list",
            "--noheadings",
            "--raw",
            "--output",
            "NAME,BACK-INO,BACK-MAJ:MIN",
        ])
        .stdin(Stdio::null())
        .output();
    match listed {
        Ok(listed) if listed.status.success() => {
            devices(&String::from_utf8_lossy(&listed.stdout), backing)
        }
        Ok(listed) => {
            eprintln!("disk: losetup --list failed with {}, so a loop device of the partial disk may stay", listed.status);
            Vec::new()
        }
        Err(err) => {
            eprintln!("disk: losetup --list did not start, so a loop device of the partial disk may stay: {err}");
            Vec::new()
        }
    }
}

/// `dev` is a `stat` device number. glibc and musl split it into its major and minor numbers this way.
fn devices(listed: &str, (inode, dev): (u64, u64)) -> Vec<String> {
    let major = ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0xfff);
    let minor = ((dev >> 12) & 0xffff_ff00) | (dev & 0xff);
    let wanted = (inode.to_string(), format!("{major}:{minor}"));
    listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let device = fields.next()?;
            let held = (fields.next()?.to_string(), fields.next()?.to_string());
            (held == wanted).then(|| device.to_string())
        })
        .collect()
}

fn report_removal(path: &Path, removed: std::io::Result<()>) {
    if let Err(err) = removed {
        if err.kind() != std::io::ErrorKind::NotFound {
            eprintln!("disk: could not remove {}: {err}", path.display());
        }
    }
}

pub(crate) fn build(
    request: &Request,
    store: &str,
    changes: &Changes,
    runner: &Runner,
    ui: &mut Ui,
) -> Result<(), Error> {
    let built = install(request, store, changes, runner, ui);
    runner.step(|| {
        changes.undo();
        Ok(())
    })?;
    built?;
    ui.note(&format!(
        "wrote out/{}/disk.{}",
        request.target,
        request.kind.name()
    ))
}

fn install(
    request: &Request,
    store: &str,
    changes: &Changes,
    runner: &Runner,
    ui: &mut Ui,
) -> Result<(), Error> {
    let dir = &request.out_dir();
    runner.step(|| {
        fs::create_dir_all(dir)
            .map_err(|err| format!("could not create {}: {err}", dir.display()))?;
        report_removal(&changes.raw, fs::remove_file(&changes.raw));
        report_removal(&changes.part, fs::remove_file(&changes.part));
        Ok(())
    })?;
    let size = match request.size {
        Some(size) => size,
        None => {
            let unpacked = runner.output(
                store_podman(store).args([
                    "image",
                    "inspect",
                    "--format",
                    "{{.Size}}",
                    &request.target_image,
                ]),
                None,
            )?;
            let unpacked = unpacked.trim().parse::<u64>().map_err(|_| {
                format!(
                    "podman image inspect gave no size for {}: {unpacked}",
                    request.target_image
                )
            })?;
            disk_size(unpacked)
        }
    };
    runner.step(|| {
        fs::File::create(&changes.raw)
            .and_then(|file| file.set_len(size))
            .map_err(|err| {
                Error::Failed(format!("could not create {}: {err}", changes.raw.display()))
            })
    })?;

    // The composefs backend of bootc reads no image from containers-storage.
    // The disk build therefore copies the target image to an OCI layout for every install.
    runner.step(|| {
        report_removal(Path::new(OCI_LAYOUT), fs::remove_dir_all(OCI_LAYOUT));
        Ok(())
    })?;
    runner.run(Command::new("skopeo").args([
        "copy",
        "-q",
        &format!("containers-storage:{}", request.target_image),
        &format!("oci:{OCI_LAYOUT}"),
    ]))?;
    let mut bootc = in_target(store, changes);
    bootc
        .arg("-v")
        .arg(format!("{}:/out", dir.display()))
        .arg("-v")
        .arg(format!("{OCI_LAYOUT}:/oci:ro"))
        .arg(&request.target_image)
        .args(["bootc", "install", "to-disk"])
        .args(install_args(request))
        .args(["--source-imgref", "oci:/oci", &format!("/out/{RAW}")]);
    runner.run(&mut bootc)?;
    render_menu(request, store, changes, runner, ui)?;

    if request.kind == Kind::Qcow2 {
        runner.run(
            Command::new("qemu-img")
                .args(["convert", "-O", "qcow2"])
                .arg(&changes.raw)
                .arg(&changes.part),
        )?;
    }
    let disk = dir.join(format!("disk.{}", request.kind.name()));
    runner.step(|| {
        if request.kind == Kind::Qcow2 {
            report_removal(&changes.raw, fs::remove_file(&changes.raw));
        }
        fs::rename(&changes.part, &disk).map_err(|err| {
            Error::Failed(format!(
                "could not move {} to {}: {err}",
                changes.part.display(),
                disk.display()
            ))
        })
    })
}

fn install_args(request: &Request) -> Vec<String> {
    let mut args = vec![
        "--via-loopback".to_string(),
        "--generic-image".into(),
        "--wipe".into(),
    ];
    if let Some(filesystem) = &request.filesystem {
        args.extend(["--filesystem".to_string(), filesystem.clone()]);
    }
    // bootc takes no bootloader named grub2. bootc installs GRUB when the install names no bootloader.
    if let Some(bootloader) = request
        .bootloader
        .as_ref()
        .filter(|bootloader| *bootloader != "grub2")
    {
        args.extend(["--bootloader".to_string(), bootloader.clone()]);
    }
    if request.composefs {
        args.push("--composefs-backend".into());
    }
    if let Some(published) = &request.published_image {
        args.extend(["--target-imgref".to_string(), published.clone()]);
    }
    args
}

/// On the running system, bootc writes a staged update as a second deployment beside the booted one.
/// The disk therefore holds twice the unpacked image.
fn disk_size(unpacked: u64) -> u64 {
    (2 * unpacked).div_ceil(GIB).max(SMALLEST_GIB) * GIB
}

// The plugin container runs no systemd.
// podman defaults to the systemd cgroup manager and the journald event log.
fn store_podman(store: &str) -> Command {
    let mut podman = Command::new("podman");
    podman
        .args(["--root", store])
        .args(["--cgroup-manager=cgroupfs", "--events-backend=file"]);
    podman
}

// bootc install to-disk documents --privileged, --pid=host and the host /dev as its requirements.
fn in_target(store: &str, changes: &Changes) -> Command {
    let mut podman = store_podman(store);
    podman
        .args(["run", "--name", changes.container])
        .args([
            "--rm",
            "--pull=never",
            "--privileged",
            "--pid=host",
            "--network=none",
            "--security-opt",
            "label=disable",
            "-v",
            "/dev:/dev",
            "-v",
        ])
        .arg(format!("{store}:/var/lib/containers/storage"));
    podman
}

fn render_menu(
    request: &Request,
    store: &str,
    changes: &Changes,
    runner: &Runner,
    ui: &mut Ui,
) -> Result<(), Error> {
    let device = runner.output(
        Command::new("losetup")
            .args(["--show", "-fP"])
            .arg(&changes.raw),
        None,
    )?;
    let device = device.trim();
    let boot = Path::new(TARGET_ROOT).join("boot");
    runner.step(|| {
        fs::create_dir_all(&boot)
            .map_err(|err| Error::Failed(format!("could not create {}: {err}", boot.display())))
    })?;
    let render_root = mount_loader_entries(device, &boot, runner)?;
    let script = format!("test -x {RENDERER} || exit {NO_RENDERER}; exec {RENDERER} {render_root}");
    let mut render = in_target(store, changes);
    render
        .arg("-v")
        .arg(format!("{TARGET_ROOT}:/target"))
        .args(["--entrypoint", ""])
        .arg(&request.target_image)
        .args(["/bin/sh", "-c", &script]);
    let status = runner.status(&mut render)?;
    match status.code() {
        Some(0) => ui.note(&format!(
            "wrote the GRUB menu because the GRUB of {} reads no BLS entries",
            request.target_image
        ))?,
        Some(NO_RENDERER) => {}
        _ => {
            return Err(Error::Failed(format!(
                "{RENDERER} in {} failed with {status}",
                request.target_image
            )))
        }
    }
    runner.run(Command::new("umount").arg(&boot))?;
    runner.run(Command::new("losetup").arg("-d").arg(device))
}

/// Either returned path is a root that holds `boot/loader/entries`.
fn mount_loader_entries(device: &str, boot: &Path, runner: &Runner) -> Result<&'static str, Error> {
    for partition in partitions(device)? {
        let mounted = runner.status(
            Command::new("mount")
                .arg(&partition)
                .arg(boot)
                .stderr(Stdio::null()),
        )?;
        if !mounted.success() {
            continue;
        }
        if boot.join("loader/entries").is_dir() {
            return Ok("/target");
        }
        if boot.join("boot/loader/entries").is_dir() {
            return Ok("/target/boot");
        }
        runner.run(Command::new("umount").arg(boot))?;
    }
    Err(Error::Failed(
        "no partition of the installed disk holds loader/entries for the GRUB menu".into(),
    ))
}

fn partitions(device: &str) -> Result<Vec<String>, String> {
    let name = Path::new(device)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("losetup named no loop device: {device}"))?;
    let entries = fs::read_dir("/dev").map_err(|err| format!("could not list /dev: {err}"))?;
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| format!("could not list /dev: {err}"))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    Ok(partitions_of(name, names)
        .into_iter()
        .map(|partition| format!("/dev/{partition}"))
        .collect())
}

fn partitions_of(device: &str, names: Vec<String>) -> Vec<String> {
    let prefix = format!("{device}p");
    let mut found: Vec<String> = names
        .into_iter()
        .filter(|name| {
            name.strip_prefix(&prefix).is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
            })
        })
        .collect();
    found.sort_by_key(|name| name[prefix.len()..].parse::<u32>().unwrap_or(u32::MAX));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(bootloader: Option<&str>, composefs: bool, published: Option<&str>) -> Request {
        Request {
            kind: Kind::Qcow2,
            target: "web".into(),
            target_image: "localhost/web:latest".into(),
            filesystem: Some("xfs".into()),
            bootloader: bootloader.map(str::to_string),
            composefs,
            published_image: published.map(str::to_string),
            size: None,
        }
    }

    #[test]
    fn grub2_installs_without_a_bootloader_argument() {
        assert_eq!(
            install_args(&request(Some("grub2"), false, None)),
            [
                "--via-loopback",
                "--generic-image",
                "--wipe",
                "--filesystem",
                "xfs"
            ]
        );
    }

    #[test]
    fn systemd_boot_composefs_and_a_published_reference_reach_bootc() {
        let args = install_args(&request(Some("systemd"), true, Some("ghcr.io/acme/web:1")));
        assert_eq!(
            args[5..],
            [
                "--bootloader",
                "systemd",
                "--composefs-backend",
                "--target-imgref",
                "ghcr.io/acme/web:1"
            ]
        );
    }

    #[test]
    fn a_disk_holds_twice_the_unpacked_image_and_at_least_twenty_gigabytes() {
        assert_eq!(disk_size(GIB), 20 * GIB);
        assert_eq!(disk_size(15 * GIB + 1), 31 * GIB);
    }

    #[test]
    fn no_bootloader_installs_grub_and_no_filesystem_takes_the_image_default() {
        let mut request = request(None, false, None);
        request.filesystem = None;
        assert_eq!(
            install_args(&request),
            ["--via-loopback", "--generic-image", "--wipe"]
        );
    }

    #[test]
    fn the_partial_files_sit_under_the_target_and_name_the_type() {
        let changes = Changes::of(&request(None, false, None));
        assert_eq!(changes.raw, Path::new("/repo/out/web/disk.raw.part"));
        assert_eq!(changes.part, Path::new("/repo/out/web/disk.qcow2.part"));
    }

    #[test]
    fn only_a_loop_device_backed_by_the_raw_file_is_detached() {
        let dev = (8 << 8) | 3;
        let listed =
            "/dev/loop0 1234 8:3\n/dev/loop1 1234 0:54\n/dev/loop2 99 8:3\n/dev/loop3 1234 8:3\n";
        assert_eq!(devices(listed, (1234, dev)), ["/dev/loop0", "/dev/loop3"]);
    }

    #[test]
    fn partitions_of_a_loop_device_come_in_number_order() {
        let names = [
            "loop1p10", "loop1p2", "loop10p1", "loop1", "loop1p1", "loop1px",
        ]
        .map(str::to_string)
        .to_vec();
        assert_eq!(
            partitions_of("loop1", names),
            ["loop1p1", "loop1p2", "loop1p10"]
        );
    }
}
