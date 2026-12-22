# plugin-disk-bootc

plugin-disk-bootc is the program of the `bootc` backend of buildc's `disk` plugin. It installs a bootc image to a qcow2 or raw disk with the `bootc install` that the image carries.

The backend's manifest and image live in the [buildc library](https://github.com/buildc-org/library/tree/main/plugins/disk/bootc). This repository releases the program that the image installs. The program reads the `disk` plugin's interface through [plugin-disk-common](https://github.com/buildc-org/plugin-disk-common).

## How buildc runs it

buildc runs it in the `disk-bootc` plugin image. The program reads its options from buildc's first line on its standard input and speaks buildc's plugin protocol from then on. Its tools are podman, skopeo, losetup, mount, mountpoint, umount and qemu-img. They write their output to the program's standard error. If the user cancels, then the program stops the running tool. It undoes the changes of the run before it exits.

## Working on it

    ./lint.sh          formatting, the dependency policy, clippy and the tests
    ./lint.sh --fix    format

A release is a `v<version>` tag that matches the version in `Cargo.toml`. It publishes a static musl build for `x86_64` and `aarch64` with its checksum, its SBOM and its provenance.
