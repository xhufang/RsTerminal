use std::{env, fs, path::PathBuf};

const ICON_PNG: &[u8] = include_bytes!("design/RsTerminal-Icon.png");
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const APP_ICON_ID: u16 = 1;

fn main() {
    println!("cargo:rerun-if-changed=design/RsTerminal-Icon.png");
    if env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("windows")
        || env::var("CARGO_CFG_TARGET_ENV").ok().as_deref() != Some("msvc")
    {
        return;
    }

    assert!(
        ICON_PNG.starts_with(b"\x89PNG\r\n\x1a\n"),
        "expected a PNG icon"
    );
    let [width, height] = [16, 20].map(|offset| {
        let pixels = u32::from_be_bytes(ICON_PNG[offset..offset + 4].try_into().unwrap());
        assert!(
            (1..=256).contains(&pixels),
            "Windows icon dimensions must be 1 to 256 pixels"
        );
        pixels as u8 // Icon directories encode 256 pixels as zero.
    });

    let mut group = Vec::from([0, 0, 1, 0, 1, 0]); // One icon image.
    group.extend_from_slice(&[width, height, 0, 0]);
    group.extend_from_slice(&1u16.to_le_bytes()); // Color planes.
    group.extend_from_slice(&32u16.to_le_bytes()); // Bits per pixel.
    group.extend_from_slice(&(ICON_PNG.len() as u32).to_le_bytes());
    group.extend_from_slice(&APP_ICON_ID.to_le_bytes());

    let mut resources = Vec::new();
    append_resource(&mut resources, 0, 0, &[]); // The .res signature is an empty record.
    append_resource(&mut resources, RT_ICON, APP_ICON_ID, ICON_PNG);
    append_resource(&mut resources, RT_GROUP_ICON, APP_ICON_ID, &group);

    let path = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"))
        .join("rsterminal-icon.res");
    fs::write(&path, resources).expect("write the Windows icon resource");
    println!("cargo:rustc-link-arg-bin=rs-terminal={}", path.display());
}

fn append_resource(output: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    output.extend_from_slice(&(data.len() as u32).to_le_bytes());
    output.extend_from_slice(&32u32.to_le_bytes()); // Header size with ordinal IDs.
    for ordinal in [kind, id] {
        output.extend_from_slice(&u16::MAX.to_le_bytes());
        output.extend_from_slice(&ordinal.to_le_bytes());
    }
    output.extend_from_slice(&[0; 16]); // Version, flags, language and characteristics.
    output.extend_from_slice(data);
    output.resize(output.len().next_multiple_of(4), 0);
}
