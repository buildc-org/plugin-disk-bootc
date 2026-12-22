mod install;

use plugin_disk_common::{Error, Kind};
use std::process::ExitCode;

fn main() -> ExitCode {
    plugin_disk_common::main(
        |request| {
            let changes = install::Changes::of(request);
            move || changes.undo()
        },
        |request, runner, ui| {
            if request.kind == Kind::Iso {
                return Err(Error::Failed(
                    "the bootc backend builds no iso disk image; it builds qcow2 or raw".into(),
                ));
            }
            let store = plugin_disk_common::image_store()?;
            install::build(request, &store, &install::Changes::of(request), runner, ui)
        },
    )
}
