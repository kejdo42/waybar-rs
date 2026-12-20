//! GTK-compatible icon theme lookup without GTK.
//!
//! Searches the XDG icon directories on demand (so a typical bar pays only
//! for the icons it actually resolves), preferring a configured theme,
//! Adwaita, and hicolor. Symbolic icons are matched before full-color icons
//! when requested, with SVG preferred over PNG.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// On-demand icon name resolver with positive and negative caching.
#[derive(Default)]
pub struct IconTheme {
    roots: Vec<PathBuf>,
    /// Theme names tried before the alphabetical remainder of a root.
    priority_themes: Vec<String>,
    cache: HashMap<String, Option<PathBuf>>,
    /// Parsed `index.theme` `Directories=` lists, cached per theme directory.
    theme_dirs: HashMap<PathBuf, Vec<PathBuf>>,
}

impl IconTheme {
    /// Standard XDG icon search path: `$HOME/.icons`,
    /// `$HOME/.local/share/icons`, `$XDG_DATA_DIRS/icons`, `/usr/share/icons`
    /// and `/usr/share/pixmaps`.
    pub fn new() -> Self {
        let mut roots = Vec::new();
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            roots.push(home.join(".icons"));
            roots.push(home.join(".local/share/icons"));
        }
        if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
            roots.push(PathBuf::from(data_home).join("icons"));
        }
        if let Some(data_dirs) = std::env::var_os("XDG_DATA_DIRS") {
            for dir in std::env::split_paths(&data_dirs) {
                roots.push(dir.join("icons"));
            }
        }
        roots.push(PathBuf::from("/usr/local/share/icons"));
        roots.push(PathBuf::from("/usr/share/icons"));
        roots.push(PathBuf::from("/usr/share/pixmaps"));

        let mut priority_themes = Vec::new();
        if let Some(theme) = std::env::var_os("WAYBAR_ICON_THEME") {
            let theme = theme.to_string_lossy().into_owned();
            if !theme.is_empty() {
                priority_themes.push(theme);
            }
        }
        if let Some(theme) = std::env::var_os("GTK_THEME") {
            let theme = theme.to_string_lossy();
            let base = theme.split(':').next().unwrap_or_default();
            if !base.is_empty() && !priority_themes.iter().any(|name| name == base) {
                priority_themes.push(base.to_string());
            }
        }
        for default in ["Adwaita", "hicolor"] {
            if !priority_themes.iter().any(|name| name == default) {
                priority_themes.push(default.to_string());
            }
        }
        Self {
            roots,
            priority_themes,
            cache: HashMap::new(),
            theme_dirs: HashMap::new(),
        }
    }

    /// Explicit search roots, in lookup order (used by the bar and tests).
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        let mut theme = Self::new();
        theme.roots = roots;
        theme.cache.clear();
        theme.theme_dirs.clear();
        theme
    }

    /// Adds a root searched before the standard directories (e.g. Waybar's
    /// bundled resource icons).
    pub fn prepend_root(&mut self, root: impl Into<PathBuf>) {
        self.roots.insert(0, root.into());
        self.cache.clear();
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Prioritises `name` before every other theme root and clears cached
    /// lookups (GTK `gtk_icon_theme_set_theme_name`).
    pub fn set_theme_name(&mut self, name: &str) {
        if name.is_empty() {
            return;
        }
        self.priority_themes.retain(|theme| theme != name);
        self.priority_themes.insert(0, name.to_string());
        self.cache.clear();
    }

    /// Resolves an icon name to a file path. Absolute or relative existing
    /// paths are returned directly.
    pub fn resolve(&mut self, name: &str) -> Option<PathBuf> {
        if name.is_empty() {
            return None;
        }
        if let Some(cached) = self.cache.get(name) {
            return cached.clone();
        }
        let resolved = self.resolve_uncached(name);
        self.cache.insert(name.to_string(), resolved.clone());
        resolved
    }

    /// GTK-compatible predicate: whether `name` resolves in this theme.
    pub fn has_icon(&mut self, name: &str) -> bool {
        self.resolve(name).is_some()
    }

    fn resolve_uncached(&mut self, name: &str) -> Option<PathBuf> {
        let direct = Path::new(name);
        if direct.is_absolute() || name.contains('/') {
            return direct.is_file().then(|| direct.to_path_buf());
        }

        let mut wanted = vec![name.to_string()];
        if let Some(base) = name.strip_suffix("-symbolic")
            && !base.is_empty()
        {
            wanted.push(base.to_string());
        }
        let symbolic_requested = name.ends_with("-symbolic");

        let mut roots: Vec<(Vec<PathBuf>, Vec<(String, PathBuf)>)> = Vec::new();
        for root in &self.roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            let mut directories: Vec<(String, PathBuf)> = Vec::new();
            let mut direct_files: Vec<PathBuf> = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(metadata) = std::fs::metadata(&path) else {
                    continue;
                };
                if metadata.is_dir() {
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    directories.push((name, path));
                } else if metadata.is_file() {
                    direct_files.push(path);
                }
            }
            directories.sort_by(|a, b| a.0.cmp(&b.0));
            roots.push((direct_files, directories));
        }
        if roots.is_empty() {
            return None;
        }

        // GTK theme inheritance: a priority theme's `Inherits=` chain is
        // searched before unrelated themes, transitively and cycle-safe.
        let mut theme_order: Vec<String> = Vec::new();
        let mut queue: Vec<String> = self.priority_themes.clone();
        let mut cursor = 0;
        while cursor < queue.len() {
            let theme = queue[cursor].clone();
            cursor += 1;
            if theme.is_empty() || theme_order.iter().any(|item| item == &theme) {
                continue;
            }
            theme_order.push(theme.clone());
            for (_, directories) in &roots {
                for (name, path) in directories {
                    if name.eq_ignore_ascii_case(&theme) {
                        for inherited in read_inherits(path) {
                            if !theme_order.iter().any(|item| item == &inherited)
                                && !queue.iter().any(|item| item == &inherited)
                            {
                                queue.push(inherited);
                            }
                        }
                    }
                }
            }
        }

        // Search each priority/inherited theme across all roots first.
        for theme in &theme_order {
            for (_, directories) in &roots {
                if let Some((_, theme_dir)) = directories
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(theme))
                {
                    let mut candidates = Vec::new();
                    self.theme_matches(theme_dir, &wanted, &mut candidates);
                    if let Some(found) = pick_best(&candidates, &wanted, symbolic_requested) {
                        return Some(found);
                    }
                }
            }
        }

        // Direct files in roots (legacy flat icon roots).
        for (direct_files, _) in &roots {
            if let Some(found) = pick_best(direct_files, &wanted, symbolic_requested) {
                return Some(found);
            }
        }
        // GTK only searches the configured theme, its `Inherits=` chain, and
        // the standard fallback themes. Scanning every unrelated theme on the
        // system made each missing icon walk tens of thousands of files.
        None
    }
}

impl IconTheme {
    /// Collects icon files matching `names` from a theme. When the theme has
    /// an `index.theme` directory list, probe those directories directly
    /// (`O(dirs)` stats) instead of recursively walking every icon in every
    /// theme on the system for each lookup. Themes without an index fall back
    /// to a recursive scan, preserving support for ad-hoc test themes.
    fn theme_matches(&mut self, theme_dir: &Path, names: &[String], out: &mut Vec<PathBuf>) {
        let dirs = self
            .theme_dirs
            .entry(theme_dir.to_path_buf())
            .or_insert_with(|| read_theme_directories(theme_dir).unwrap_or_default());
        if dirs.is_empty() {
            collect_matches(theme_dir, names, out);
            return;
        }
        let mut filenames = Vec::new();
        for name in names {
            for variant in [
                format!("{name}.svg"),
                format!("{name}.png"),
                format!("{name}.symbolic.svg"),
                format!("{name}.symbolic.png"),
            ] {
                filenames.push(variant);
            }
        }
        for dir in dirs.iter() {
            for filename in &filenames {
                let path = dir.join(filename);
                if let Ok(metadata) = std::fs::metadata(&path)
                    && metadata.is_file()
                {
                    out.push(path);
                }
            }
        }
    }
}

/// Parses the `Directories=` entries from `<theme>/index.theme`.
fn read_theme_directories(theme_dir: &Path) -> Option<Vec<PathBuf>> {
    let content = std::fs::read_to_string(theme_dir.join("index.theme")).ok()?;
    let mut dirs = Vec::new();
    let mut in_icon_theme = false;
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_icon_theme = line.eq_ignore_ascii_case("[Icon Theme]");
            continue;
        }
        if !in_icon_theme {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.eq_ignore_ascii_case("Directories") || key.eq_ignore_ascii_case("ScaledDirectories")
        {
            for entry in value.split(',') {
                let entry = entry.trim();
                if !entry.is_empty() && !entry.contains("..") && !entry.starts_with('/') {
                    let path = theme_dir.join(entry);
                    if !dirs.contains(&path) {
                        dirs.push(path);
                    }
                }
            }
        }
    }
    (!dirs.is_empty()).then_some(dirs)
}

/// Reads `Inherits=` from `<theme>/index.theme` (`[Icon Theme]` section).
fn read_inherits(theme_dir: &Path) -> Vec<String> {
    let Ok(content) = std::fs::read_to_string(theme_dir.join("index.theme")) else {
        return Vec::new();
    };
    content
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (key, value) = line.split_once('=')?;
            key.trim().eq_ignore_ascii_case("Inherits").then(|| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
        })
        .flatten()
        .collect()
}

fn collect_matches(dir: &Path, names: &[String], out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            collect_matches(&path, names, out);
        } else if metadata.is_file() {
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            for (index, name) in names.iter().enumerate() {
                let svg = format!("{name}.svg");
                let png = format!("{name}.png");
                let symbolic_svg = format!("{name}.symbolic.svg");
                let symbolic_png = format!("{name}.symbolic.png");
                if file_name == svg
                    || file_name == png
                    || file_name == symbolic_svg
                    || file_name == symbolic_png
                {
                    // Encode the fallback-name rank into the ordering score
                    // by keeping only exact matches in the first pass.
                    let _ = index;
                    out.push(path.clone());
                    break;
                }
            }
        }
    }
}

fn pick_best(
    candidates: &[PathBuf],
    names: &[String],
    symbolic_requested: bool,
) -> Option<PathBuf> {
    candidates
        .iter()
        .filter_map(|path| score(path, names, symbolic_requested).map(|score| (score, path)))
        .min_by(|(a_score, a_path), (b_score, b_path)| {
            a_score.cmp(b_score).then_with(|| a_path.cmp(b_path))
        })
        .map(|(_, path)| path.clone())
}

fn score(path: &Path, names: &[String], symbolic_requested: bool) -> Option<u32> {
    let file_name = path.file_name()?.to_str()?;
    let mut name_rank = None;
    for (index, name) in names.iter().enumerate() {
        let variants = [
            format!("{name}.svg"),
            format!("{name}.png"),
            format!("{name}.symbolic.svg"),
            format!("{name}.symbolic.png"),
        ];
        if variants.iter().any(|variant| variant == file_name) {
            name_rank = Some(index as u32);
            break;
        }
    }
    let name_rank = name_rank?;
    let text = path.to_string_lossy().to_ascii_lowercase();
    let has_symbolic = text.contains("symbolic") || file_name.contains(".symbolic.");
    let is_svg = file_name.ends_with(".svg");
    let mut score = name_rank * 10_000;
    if symbolic_requested {
        if !has_symbolic {
            score += 500;
        }
    } else if has_symbolic {
        score += 400;
    }
    if !is_svg {
        score += 300;
    }
    // Prefer conventional bar icon sizes when paths are size-indexed.
    for (ideal, bonus) in [("16", 0u32), ("22", 4), ("24", 2), ("scalable", 1)] {
        if text
            .split('/')
            .any(|segment| segment == ideal || segment == format!("{ideal}x{ideal}"))
        {
            score += bonus;
            break;
        }
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "waybar-engine-icon-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolves_symbolic_svg_from_theme_subdir() {
        let root = temp_dir("svg");
        let dir = root.join("Adwaita/symbolic/status");
        std::fs::create_dir_all(&dir).unwrap();
        let expected = dir.join("audio-volume-high-symbolic.svg");
        std::fs::write(&expected, "<svg/>").unwrap();
        let mut theme = IconTheme::with_roots(vec![root.clone()]);
        assert_eq!(
            theme.resolve("audio-volume-high-symbolic"),
            Some(expected.clone())
        );
        // Cached second lookup.
        assert_eq!(theme.resolve("audio-volume-high-symbolic"), Some(expected));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn prefers_symbolic_and_svg_for_symbolic_request() {
        let root = temp_dir("prefer");
        let color_dir = root.join("hicolor/24x24/apps");
        let sym_dir = root.join("Adwaita/symbolic/apps");
        std::fs::create_dir_all(&color_dir).unwrap();
        std::fs::create_dir_all(&sym_dir).unwrap();
        let color = color_dir.join("demo-symbolic.png");
        let symbolic = sym_dir.join("demo-symbolic.svg");
        std::fs::write(&color, b"x").unwrap();
        std::fs::write(&symbolic, b"x").unwrap();
        let mut theme = IconTheme::with_roots(vec![root.clone()]);
        assert_eq!(theme.resolve("demo-symbolic"), Some(symbolic));
        assert_eq!(theme.resolve("missing-icon"), None);
        assert_eq!(theme.resolve("missing-icon"), None);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn uses_index_theme_directories_without_full_tree_scan() {
        let root = temp_dir("indexed");
        let dir = root.join("IndexedTheme/16x16/apps");
        std::fs::create_dir_all(&dir).unwrap();
        let expected = dir.join("demo.svg");
        std::fs::write(&expected, "<svg/>").unwrap();
        // An icon in an unlisted directory must not be picked up; the theme
        // declares exactly which directories belong to it.
        let hidden_dir = root.join("IndexedTheme/other");
        std::fs::create_dir_all(&hidden_dir).unwrap();
        std::fs::write(hidden_dir.join("hidden.svg"), "<svg/>").unwrap();
        std::fs::write(
            root.join("IndexedTheme/index.theme"),
            "[Icon Theme]\nName=Indexed\nDirectories=16x16/apps\n",
        )
        .unwrap();
        let mut theme = IconTheme::with_roots(vec![root.clone()]);
        theme.set_theme_name("IndexedTheme");
        assert_eq!(theme.resolve("demo"), Some(expected));
        assert_eq!(theme.resolve("hidden"), None);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn absolute_path_is_returned_when_present() {
        let root = temp_dir("direct");
        let file = root.join("custom.svg");
        std::fs::write(&file, "<svg/>").unwrap();
        let mut theme = IconTheme::with_roots(vec![]);
        assert_eq!(theme.resolve(file.to_str().unwrap()), Some(file.clone()));
        assert_eq!(theme.resolve("/no/such/icon.svg"), None);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn follows_symlinks_and_inherits_theme() {
        let root = temp_dir("inherit");
        let parent_dir = root.join("ParentTheme/scalable/status");
        std::fs::create_dir_all(&parent_dir).unwrap();
        let icon = parent_dir.join("demo-symbolic.svg");
        std::fs::write(&icon, "<svg/>").unwrap();
        let child_dir = root.join("ChildTheme");
        std::fs::create_dir_all(&child_dir).unwrap();
        std::fs::write(
            child_dir.join("index.theme"),
            "[Icon Theme]\nName=Child\nInherits=ParentTheme\n",
        )
        .unwrap();
        let symlink_dir = root.join("LinkTheme");
        std::fs::create_dir_all(&symlink_dir).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&parent_dir, symlink_dir.join("scalable")).unwrap();
        let mut theme = IconTheme::with_roots(vec![root.clone()]);
        theme.set_theme_name("ChildTheme");
        let resolved = theme.resolve("demo-symbolic").expect("inherited icon");
        assert_eq!(
            std::fs::canonicalize(&resolved).unwrap(),
            std::fs::canonicalize(&icon).unwrap()
        );
        let mut link_theme = IconTheme::with_roots(vec![root.clone()]);
        link_theme.set_theme_name("LinkTheme");
        let resolved = link_theme.resolve("demo-symbolic").expect("symlinked icon");
        assert_eq!(
            std::fs::canonicalize(&resolved).unwrap(),
            std::fs::canonicalize(&icon).unwrap()
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn reads_scaled_directories_alongside_regular_ones() {
        let root = temp_dir("scaled");
        let theme_dir = root.join("ScaledTheme");
        let scaled_dir = theme_dir.join("32x32@2x/apps");
        let regular_dir = theme_dir.join("48x48/apps");
        std::fs::create_dir_all(&scaled_dir).unwrap();
        std::fs::create_dir_all(&regular_dir).unwrap();
        std::fs::write(
            theme_dir.join("index.theme"),
            "[Icon Theme]\nDirectories=48x48/apps\nScaledDirectories=32x32@2x/apps\n",
        )
        .unwrap();
        let regular_icon = regular_dir.join("regular.png");
        let scaled_icon = scaled_dir.join("scaled.png");
        std::fs::write(&regular_icon, b"x").unwrap();
        std::fs::write(&scaled_icon, b"x").unwrap();
        let mut theme = IconTheme::with_roots(vec![root.clone()]);
        theme.set_theme_name("ScaledTheme");
        assert_eq!(theme.resolve("regular"), Some(regular_icon));
        assert_eq!(theme.resolve("scaled"), Some(scaled_icon));
        std::fs::remove_dir_all(root).ok();
    }
}
