//! Exclusion rules shared by every index source
//!
//! Rules are matched by name at any depth unless they are full paths. Heavy
//! directories are pruned but keep their own row, so searching for
//! `node_modules` still finds the folder

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

/// Attributes of an entry that influence exclusion
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Attributes {
    pub hidden: bool,
    pub system: bool,
}

/// What the indexer should do with an entry
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    /// Index the entry and descend into it
    Keep,
    /// Index the entry itself, but skip everything below it
    Prune,
    /// Do not index the entry, nor anything below it
    Drop,
}

/// User-tunable exclusion rules. The defaults are the shipped policy
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RulesConfig {
    pub skip_hidden_dirs: bool,
    pub skip_system_attr: bool,
    pub prune_but_keep_dir_row: Vec<String>,
    pub exclude_names: Vec<String>,
    pub exclude_paths: Vec<String>,
    pub exclude_globs: Vec<String>,
}

impl Default for RulesConfig {
    fn default() -> Self {
        Self {
            skip_hidden_dirs: true,
            skip_system_attr: true,
            prune_but_keep_dir_row: words(&[
                "node_modules",
                ".git",
                "__pycache__",
                ".venv",
                "bower_components",
                "jspm_packages",
                ".pnpm-store",
                ".yarn",
                ".npm",
                "site-packages",
                ".tox",
                ".mypy_cache",
                ".pytest_cache",
                ".ruff_cache",
                ".ipynb_checkpoints",
                ".gradle",
                ".m2",
                ".nuget",
                ".ivy2",
                ".sbt",
                ".gem",
                ".bundle",
                ".cpan",
                ".pub-cache",
                ".cocoapods",
                "Pods",
                ".conda",
                ".next",
                ".nuxt",
                ".svelte-kit",
                ".turbo",
                ".parcel-cache",
                ".angular",
                ".cache",
                "CMakeFiles",
                ".vs",
                ".idea",
                ".vscode-server",
                ".eclipse",
                ".metadata",
                "DerivedData",
                ".dart_tool",
                ".terraform",
                ".serverless",
                ".minikube",
                ".vagrant",
                ".android",
                "GPUCache",
                "Code Cache",
                "ShaderCache",
                "DawnCache",
                "GrShaderCache",
                "Service Worker",
                "CacheStorage",
                "INetCache",
                "WebCache",
                "D3DSCache",
                "shadercache",
                "downloading",
                "Crashpad",
                "CrashDumps",
                "Crash Reports",
            ]),
            exclude_names: words(&[
                "$MFT",
                "$MFTMirr",
                "$LogFile",
                "$Volume",
                "$AttrDef",
                "$Bitmap",
                "$Boot",
                "$BadClus",
                "$Secure",
                "$UpCase",
                "$Extend",
                "$Recycle.Bin",
                "System Volume Information",
                "$WinREAgent",
                "$SysReset",
                "$Windows.~BT",
                "$Windows.~WS",
                "Recovery",
                "Config.Msi",
                "MSOCache",
                ".svn",
                ".hg",
                ".bzr",
                "CVS",
                ".cargo",
                ".rustup",
                "pagefile.sys",
                "hiberfil.sys",
                "swapfile.sys",
                "DumpStack.log.tmp",
            ]),
            exclude_paths: words(&[
                r"C:\Windows\WinSxS",
                r"C:\Windows\Installer",
                r"C:\Windows\SoftwareDistribution",
                r"C:\Windows\servicing",
                r"C:\Windows\assembly",
                r"C:\Windows\Microsoft.NET",
                r"C:\Windows\Logs",
                r"C:\Windows\Temp",
                r"C:\Windows\Prefetch",
                r"C:\Windows\CSC",
                r"C:\Windows\System32\DriverStore",
                r"C:\Windows\System32\config",
                r"C:\Windows\System32\winevt",
                r"C:\Windows\System32\LogFiles",
                r"C:\Windows\SysWOW64",
                r"C:\ProgramData\Microsoft\Windows\WER",
                r"C:\ProgramData\Microsoft\Windows Defender",
                r"C:\ProgramData\Package Cache",
                r"C:\ProgramData\Microsoft\Search",
            ]),
            exclude_globs: words(&[
                "*.tmp",
                "*.temp",
                "*.lock",
                "*.lck",
                "*.swp",
                "*.swo",
                "~$*",
                ".~lock.*",
                "*.part",
                "*.partial",
                "*.crdownload",
                "*.pyc",
                "*.pyo",
                "*.class",
                "*.o",
                "*.obj",
                "*.pdb",
                "*.dmp",
                "*.mdmp",
                "*.etl",
                "*.evtx",
                "*.rlib",
                "*.rmeta",
                "*.ilk",
                "*.exp",
                "*.idb",
                "*.ncb",
                "*.suo",
                "*.user",
                "thumbs.db",
                "ehthumbs.db",
                "desktop.ini",
                ".DS_Store",
                "*.manifest",
                "*.mum",
                "*.cat",
                "*.mui",
                "ntuser.dat*",
                "usrclass.dat*",
                "*.regtrans-ms",
                "*.blf",
                "*.vhd",
                "*.vhdx",
                "*.vmdk",
                "*.ova",
            ]),
        }
    }
}

/// Directory names that only count as junk next to a project file
const CONDITIONAL_NAMES: &[&str] = &["target", "build", "dist", "out", "bin", "obj", "vendor"];

/// Bump when the matching logic changes in a way the rules hash must notice
const RULES_VERSION: u8 = 2;

#[derive(Clone, Copy, Debug, Default)]
struct ProjectMarkers {
    cargo: bool,
    package: bool,
    composer: bool,
    go: bool,
    cmake: bool,
    csproj: bool,
}

#[derive(Clone, Debug)]
pub struct Rules {
    config: RulesConfig,
    prune_names: HashSet<String>,
    exclude_names: HashSet<String>,
    exclude_paths: Vec<String>,
    exclude_globs: GlobSet,
    /// Sibling manifest probes cached per parent directory for one scan
    markers: Arc<Mutex<HashMap<PathBuf, ProjectMarkers>>>,
}

impl Rules {
    pub fn new(config: RulesConfig) -> Result<Self, globset::Error> {
        let mut globs = GlobSetBuilder::new();
        for pattern in &config.exclude_globs {
            globs.add(GlobBuilder::new(pattern).case_insensitive(true).build()?);
        }
        Ok(Self {
            prune_names: lowercase_set(&config.prune_but_keep_dir_row),
            exclude_names: lowercase_set(&config.exclude_names),
            exclude_paths: config
                .exclude_paths
                .iter()
                .map(|path| normalize_path(path))
                .filter(|path| !path.is_empty())
                .collect(),
            exclude_globs: globs.build()?,
            markers: Arc::new(Mutex::new(HashMap::new())),
            config,
        })
    }

    /// Rules that exclude nothing, used when the defaults fail to build
    pub fn empty() -> Self {
        Self {
            config: RulesConfig {
                skip_hidden_dirs: false,
                skip_system_attr: false,
                prune_but_keep_dir_row: Vec::new(),
                exclude_names: Vec::new(),
                exclude_paths: Vec::new(),
                exclude_globs: Vec::new(),
            },
            prune_names: HashSet::new(),
            exclude_names: HashSet::new(),
            exclude_paths: Vec::new(),
            exclude_globs: GlobSet::empty(),
            markers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn config(&self) -> &RulesConfig {
        &self.config
    }

    /// Decides what to do with one entry
    ///
    /// `priority` marks entries below user document folders: exclusions never
    /// remove anything there
    pub fn decide(
        &self,
        path: &str,
        name: &str,
        is_dir: bool,
        attributes: Attributes,
        priority: bool,
    ) -> Decision {
        if priority {
            return Decision::Keep;
        }
        let lower = lower_name(name);

        if is_dir && self.config.skip_hidden_dirs && (attributes.hidden || lower.starts_with('.')) {
            return Decision::Drop;
        }
        if is_dir && self.config.skip_system_attr && attributes.system {
            return Decision::Drop;
        }

        // The entry itself is a heavy directory: keep the row, skip the contents
        if is_dir && self.prune_names.contains(lower.as_ref()) {
            return Decision::Prune;
        }

        if self.exclude_names.contains(lower.as_ref()) {
            return Decision::Drop;
        }

        if is_dir && self.is_conditional_project_dir(lower.as_ref(), path) {
            return Decision::Prune;
        }

        if !self.exclude_paths.is_empty() {
            let lower_path = normalize_path(path);
            for prefix in &self.exclude_paths {
                if lower_path == *prefix {
                    return if is_dir {
                        Decision::Prune
                    } else {
                        Decision::Drop
                    };
                }
                if lower_path
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with('\\'))
                {
                    return Decision::Drop;
                }
            }
        }

        if self.exclude_globs.is_match(lower.as_ref()) {
            return Decision::Drop;
        }

        Decision::Keep
    }

    fn is_conditional_project_dir(&self, name: &str, path: &str) -> bool {
        if !CONDITIONAL_NAMES.contains(&name) {
            return false;
        }
        // The project file is a sibling of the directory, not inside it
        let Some(parent) = Path::new(path).parent() else {
            return false;
        };
        let markers = self.project_markers(parent);
        match name {
            "target" => markers.cargo,
            "vendor" => markers.composer || markers.go,
            "bin" | "obj" => markers.csproj || markers.package,
            _ => markers.package || markers.cmake || markers.csproj,
        }
    }

    fn project_markers(&self, parent: &Path) -> ProjectMarkers {
        let mut cache = crate::index::lock(&self.markers);
        if let Some(&markers) = cache.get(parent) {
            return markers;
        }
        let markers = probe_project_markers(parent);
        cache.insert(parent.to_path_buf(), markers);
        markers
    }
}

/// Stable hash of an exclusion configuration
pub fn rules_hash(config: &RulesConfig) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    hash = fnv1a(&[RULES_VERSION], hash);
    hash = fnv1a(&[u8::from(config.skip_hidden_dirs)], hash);
    hash = fnv1a(&[u8::from(config.skip_system_attr)], hash);
    for list in [
        &config.prune_but_keep_dir_row,
        &config.exclude_names,
        &config.exclude_paths,
        &config.exclude_globs,
    ] {
        let mut sorted: Vec<&String> = list.iter().collect();
        sorted.sort();
        for value in sorted {
            hash = fnv1a(value.as_bytes(), hash);
            hash = fnv1a(&[0], hash);
        }
        hash = fnv1a(&[0xff], hash);
    }
    hash
}

fn words<const N: usize>(values: &[&str; N]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn lowercase_set(values: &[String]) -> HashSet<String> {
    values.iter().map(|value| value.to_lowercase()).collect()
}

fn lower_name(name: &str) -> std::borrow::Cow<'_, str> {
    if name.is_ascii() {
        if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(name.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(name)
        }
    } else {
        std::borrow::Cow::Owned(name.to_lowercase())
    }
}

fn normalize_path(path: &str) -> String {
    path.replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn probe_project_markers(dir: &Path) -> ProjectMarkers {
    let mut markers = ProjectMarkers::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return markers;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.eq_ignore_ascii_case("Cargo.toml") {
            markers.cargo = true;
        } else if name.eq_ignore_ascii_case("package.json") {
            markers.package = true;
        } else if name.eq_ignore_ascii_case("composer.json") {
            markers.composer = true;
        } else if name.eq_ignore_ascii_case("go.mod") {
            markers.go = true;
        } else if name.eq_ignore_ascii_case("CMakeLists.txt") {
            markers.cmake = true;
        } else if entry
            .path()
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("csproj"))
        {
            markers.csproj = true;
        }
    }
    markers
}

fn fnv1a(bytes: &[u8], mut hash: u64) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
#[path = "tests/rules.rs"]
mod tests;
