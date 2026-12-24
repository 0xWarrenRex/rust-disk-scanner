use egui::Color32;
use std::time::Duration;

/// Format bytes into human-readable string (e.g., 12.34 GB)
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;

    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

/// Format integer with thousand separators (e.g., 1,234,567)
pub fn format_count(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &ch) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch as char);
    }
    out
}

/// Format elapsed duration cleanly
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 1.0 {
        format!("{:.0} ms", secs * 1000.0)
    } else if secs < 60.0 {
        format!("{:.2} s", secs)
    } else {
        let mins = (secs / 60.0).floor() as u64;
        let rem = secs - (mins as f64 * 60.0);
        format!("{}m {:.1}s", mins, rem)
    }
}

/// Deterministic, visually pleasing color for directories or file extensions
pub fn color_for_item(name: &str, is_dir: bool) -> Color32 {
    if is_dir {
        // Warm folder palette varied slightly by name hash
        let palette = [
            Color32::from_rgb(56, 132, 224),
            Color32::from_rgb(46, 158, 198),
            Color32::from_rgb(72, 118, 214),
            Color32::from_rgb(52, 168, 154),
            Color32::from_rgb(92, 112, 218),
        ];
        return palette[simple_hash(name) % palette.len()];
    }

    let ext = name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        // Video / Media
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" => {
            Color32::from_rgb(214, 92, 92)
        }
        // Audio
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" => Color32::from_rgb(224, 132, 68),
        // Images
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "psd" | "ico" => {
            Color32::from_rgb(174, 102, 214)
        }
        // Archives & Disk images
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "iso" | "img" | "vhd" | "vhdx" => {
            Color32::from_rgb(212, 162, 54)
        }
        // Executables & Libraries
        "exe" | "dll" | "msi" | "sys" | "so" | "dylib" | "bin" => {
            Color32::from_rgb(76, 175, 112)
        }
        // Documents & Data
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "json"
        | "xml" | "csv" | "db" | "sqlite" => Color32::from_rgb(84, 164, 212),
        // Code
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "h" | "java" | "go" | "cs" => {
            Color32::from_rgb(106, 186, 168)
        }
        _ => {
            let fallback = [
                Color32::from_rgb(122, 136, 152),
                Color32::from_rgb(138, 128, 156),
                Color32::from_rgb(114, 146, 146),
                Color32::from_rgb(148, 136, 122),
            ];
            fallback[simple_hash(&ext) % fallback.len()]
        }
    }
}

fn simple_hash(s: &str) -> usize {
    let mut h: usize = 5381;
    for b in s.bytes() {
        h = h.wrapping_mul(33).wrapping_add(b as usize);
    }
    h
}
