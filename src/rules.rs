//! Exclusion rules shared by every index source.
//!
//! Rules are matched by name at any depth unless they are full paths. Heavy
//! directories are pruned but keep their own row, so searching for
//! `node_modules` still finds the folder.

use std::collections::HashSet;
use std::path::Path;

use globset::{Glob, GlobSet, GlobSetBuilder};

/// Attributes of an entry that influence exclusion.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Attributes {
    pub hidden: bool,
    pub system: bool,
}

/// What the indexer should do with an entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    /// Index the entry and descend into it.
    Keep,
    /// Index the entry itself, but skip everything below it.
    Prune,
    /// Do not index the entry, nor anything below it.
    Drop,
}

/// User-tunable exclusion rules. The defaults are the shipped policy.
#[derive(Clone, Debug, Eq, PartialEq)]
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

/// Directory names that only count as junk next to a project file.
const CONDITIONAL_NAMES: &[&str] = &["target", "build", "dist", "out", "bin", "obj", "vendor"];

/// Bump when the matching logic changes in a way the rules hash must notice.
const RULES_VERSION: u8 = 1;

#[derive(Clone)]
pub struct Rules {
    config: RulesConfig,
    prune_names: HashSet<String>,
    exclude_names: HashSet<String>,
    exclude_paths: Vec<String>,
    exclude_globs: GlobSet,
}

impl Rules {
    pub fn new(config: RulesConfig) -> Result<Self, globset::Error> {
        let mut globs = GlobSetBuilder::new();
        for pattern in &config.exclude_globs {
            globs.add(Glob::new(pattern)?);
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
            config,
        })
    }

    /// Rules that exclude nothing, used when the defaults fail to build.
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
        }
    }

    pub fn config(&self) -> &RulesConfig {
        &self.config
    }

    /// Stable hash of the rules, stored in the index cache header.
    pub fn settings_hash(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        hash = fnv1a(&[RULES_VERSION], hash);
        hash = fnv1a(&[u8::from(self.config.skip_hidden_dirs)], hash);
        hash = fnv1a(&[u8::from(self.config.skip_system_attr)], hash);
        for list in [
            &self.config.prune_but_keep_dir_row,
            &self.config.exclude_names,
            &self.config.exclude_paths,
            &self.config.exclude_globs,
        ] {
            let mut sorted = list.clone();
            sorted.sort();
            for value in sorted {
                hash = fnv1a(value.as_bytes(), hash);
                hash = fnv1a(&[0], hash);
            }
            hash = fnv1a(&[0xff], hash);
        }
        hash
    }

    /// Decides what to do with one entry.
    ///
    /// `priority` marks entries below user document folders: exclusions never
    /// remove anything there.
    pub fn decide(
        &self,
        path: &str,
        name: &str,
        is_dir: bool,
        attributes: Attributes,
        priority: bool,
    ) -> Decision {
        let lower = lower_name(name);

        if is_dir && self.config.skip_hidden_dirs && (attributes.hidden || lower.starts_with('.')) {
            return Decision::Drop;
        }
        if is_dir && self.config.skip_system_attr && attributes.system {
            return Decision::Drop;
        }
        if priority {
            return Decision::Keep;
        }

        // The entry itself is a heavy directory: keep the row, skip the contents.
        if is_dir && self.prune_names.contains(lower.as_ref()) {
            return Decision::Prune;
        }

        // Anything below a pruned or excluded directory goes away.
        if self.has_excluded_ancestor(path) {
            return Decision::Drop;
        }

        if self.exclude_names.contains(lower.as_ref()) {
            return Decision::Drop;
        }

        if is_dir && is_conditional_project_dir(lower.as_ref(), path) {
            return Decision::Prune;
        }

        for prefix in &self.exclude_paths {
            if path_eq(path, prefix) {
                return if is_dir {
                    Decision::Prune
                } else {
                    Decision::Drop
                };
            }
            if path_starts_with(path, prefix) {
                return Decision::Drop;
            }
        }

        if self.exclude_globs.is_match(lower.as_ref()) {
            return Decision::Drop;
        }

        Decision::Keep
    }

    fn has_excluded_ancestor(&self, path: &str) -> bool {
        let mut parts = path.split('\\').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            if part.is_empty() {
                continue;
            }
            let lower = lower_name(part);
            if self.prune_names.contains(lower.as_ref())
                || self.exclude_names.contains(lower.as_ref())
            {
                return true;
            }
        }
        false
    }
}

fn words<const N: usize>(values: &[&str; N]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn lowercase_set(values: &[String]) -> HashSet<String> {
    values.iter().map(|value| value.to_lowercase()).collect()
}

fn lower_name(name: &str) -> std::borrow::Cow<'_, str> {
    if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(name.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(name)
    }
}

fn normalize_path(path: &str) -> String {
    path.replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn path_eq(path: &str, prefix: &str) -> bool {
    path.len() == prefix.len() && path.as_bytes().eq_ignore_ascii_case(prefix.as_bytes())
}

fn path_starts_with(path: &str, prefix: &str) -> bool {
    path.len() > prefix.len()
        && path.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        && path.as_bytes().get(prefix.len()) == Some(&b'\\')
}

fn is_conditional_project_dir(name: &str, path: &str) -> bool {
    if !CONDITIONAL_NAMES.contains(&name) {
        return false;
    }
    // The project file is a sibling of the directory, not inside it.
    let Some(parent) = Path::new(path).parent() else {
        return false;
    };
    match name {
        "target" => parent.join("Cargo.toml").exists(),
        "vendor" => parent.join("composer.json").exists() || parent.join("go.mod").exists(),
        "bin" | "obj" => has_csproj(parent) || parent.join("package.json").exists(),
        _ => {
            parent.join("package.json").exists()
                || parent.join("CMakeLists.txt").exists()
                || has_csproj(parent)
        }
    }
}

fn has_csproj(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .path()
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("csproj"))
    })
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
