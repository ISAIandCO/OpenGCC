use std::io;

#[derive(Clone, Copy)]
pub struct Lighting {
    pub brightness: u8,
    pub rgb: bool,
    pub palette: Option<usize>,
}

// The historical profile transport is retired. Even a read starts
// with SetFeature. No current device has a qualified query contract.
pub fn controls(change: Option<(u8, Option<usize>)>) -> io::Result<Option<Lighting>> {
    if change.is_some() {
        return Err(io::Error::other(
            "No qualified keyboard lighting collection",
        ));
    }
    Ok(None)
}

#[test]
fn passive_probe_never_opens_or_sends_to_hid() {
    assert!(controls(None).unwrap().is_none());
    assert!(controls(Some((100, None))).is_err());
}
