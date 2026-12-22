//! The licences of everything built into the app (`THIRD-PARTY-NOTICES.txt`, see `licenses/`).
//! They travel packed inside the exe and open in Notepad from Settings > About.

use std::io::Read;
use std::process::Command;

static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/notices.z"));

fn text() -> std::io::Result<String> {
    let mut s = String::new();
    flate2::read::ZlibDecoder::new(PACKED).read_to_string(&mut s)?;
    Ok(s)
}

/// Write the notices next to the app's other data and show them.
pub fn open() -> Result<(), String> {
    let err = |e: std::io::Error| format!("Could not open the licences: {e}");
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(vrcwaypoint::sys::data_name());
    std::fs::create_dir_all(&dir).map_err(err)?;
    let path = dir.join("THIRD-PARTY-NOTICES.txt");
    std::fs::write(&path, text().map_err(err)?).map_err(err)?;
    Command::new("notepad.exe").arg(path).spawn().map_err(err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_notices_name_what_we_ship() {
        let t = super::text().unwrap();
        for part in [
            "Inter",
            "Lucide",
            "dioxus-components",
            "WebView2",
            "Rust standard",
        ] {
            assert!(t.contains(part), "{part} is missing");
        }
        assert!(t.contains("GNU GENERAL PUBLIC LICENSE"));
    }
}
