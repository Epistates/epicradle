//! Shared by sandbox settings, the CLI preview, workspace discovery and child environments.

use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
pub struct Preset {
    pub name: &'static str,
    pub summary: &'static str,
    pub caution: &'static str,
    /// Flat list for callers of the original presets API.
    pub paths: &'static [&'static str],
    /// Each group names one cache. An explicit variable replaces all defaults in its group.
    pub caches: &'static [&'static [&'static str]],
    /// Documentation only. These files never become grants.
    pub config: &'static [&'static str],
    /// Exact filenames or simple suffixes, with no filesystem globbing.
    pub manifests: &'static [&'static str],
}

macro_rules! toolchain {
    ($name:literal, $summary:literal, $caution:literal,
     manifests: [$($marker:literal),+ $(,)?],
     config: [$($config:literal),* $(,)?],
     caches: [$([$($path:literal),+ $(,)?]),+ $(,)?] $(,)?) => {
        Preset {
            name: $name, summary: $summary, caution: $caution,
            manifests: &[$($marker),+], config: &[$($config),*],
            paths: &[$($($path),+),+],
            caches: &[$(&[$($path),+]),+],
        }
    };
}

/// Built-in presets for macOS and Linux. Limit each grant to existing cache directories.
pub const PRESETS: &[Preset] = &[
    toolchain!(
        "rust",
        "Cargo registry and Git checkouts",
        "Changes affect dependencies built by other projects. Cargo home and its lock files stay outside the grant.",
        manifests: ["Cargo.toml"],
        config: ["~/.cargo/config.toml", "$CARGO_HOME/config.toml"],
        caches: [["$CARGO_HOME/registry", "~/.cargo/registry"], ["$CARGO_HOME/git", "~/.cargo/git"]],
    ),
    toolchain!(
        "node",
        "npm, Yarn, pnpm and Bun caches",
        "Cached packages can be reused by other projects. Global pnpm executables are outside its store.",
        manifests: [
            "package.json",
            "tsconfig.json",
            "pnpm-workspace.yaml",
            "yarn.lock",
            "pnpm-lock.yaml",
            "bun.lock",
            "bun.lockb",
            "package-lock.json",
        ],
        config: ["~/.npmrc", "~/.yarnrc.yml", "~/.config/pnpm/rc", "~/.bunfig.toml"],
        caches: [
            ["$npm_config_cache", "$NPM_CONFIG_CACHE", "~/.npm"],
            ["$YARN_CACHE_FOLDER", "$XDG_CACHE_HOME/yarn", "~/.cache/yarn", "~/Library/Caches/Yarn"],
            ["$PNPM_HOME/store", "$XDG_DATA_HOME/pnpm/store", "~/.local/share/pnpm/store", "~/Library/pnpm/store"],
            ["$BUN_INSTALL_CACHE_DIR", "~/.bun/install/cache"],
        ],
    ),
    toolchain!(
        "python",
        "pip, uv and Poetry caches",
        "Cached wheels and Poetry environments may be shared across projects.",
        manifests: [
            "pyproject.toml",
            "requirements.txt",
            "setup.py",
            "setup.cfg",
            "Pipfile",
            "uv.lock",
            "poetry.lock",
            "environment.yml",
        ],
        config: [
            "~/.config/pip/pip.conf",
            "~/.pip/pip.conf",
            "~/Library/Application Support/pip/pip.conf",
            "~/.config/uv/uv.toml",
            "~/.config/pypoetry/config.toml",
            "~/Library/Application Support/pypoetry/config.toml",
        ],
        caches: [
            ["$PIP_CACHE_DIR", "$XDG_CACHE_HOME/pip", "~/.cache/pip", "~/Library/Caches/pip"],
            ["$UV_CACHE_DIR", "$XDG_CACHE_HOME/uv", "~/.cache/uv", "~/Library/Caches/uv"],
            ["$POETRY_CACHE_DIR", "$XDG_CACHE_HOME/pypoetry", "~/.cache/pypoetry", "~/Library/Caches/pypoetry"],
        ],
    ),
    toolchain!(
        "go",
        "Go module and build caches",
        "Module sources and compiled objects can be used by other projects.",
        manifests: ["go.mod", "go.work"],
        config: ["~/.config/go/env", "~/Library/Application Support/go/env"],
        caches: [
            ["$GOMODCACHE", "$GOPATH/pkg/mod", "~/go/pkg/mod"],
            ["$GOCACHE", "$XDG_CACHE_HOME/go-build", "~/.cache/go-build", "~/Library/Caches/go-build"],
        ],
    ),
    toolchain!(
        "jvm",
        "Gradle and Maven caches",
        "Includes wrapper distributions that Gradle may execute in other projects.",
        manifests: ["pom.xml", "build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"],
        config: [
            "~/.gradle/gradle.properties",
            "~/.gradle/init.d",
            "$GRADLE_USER_HOME/gradle.properties",
            "~/.m2/settings.xml",
        ],
        caches: [
            ["$GRADLE_USER_HOME/caches", "~/.gradle/caches"],
            ["$GRADLE_USER_HOME/wrapper/dists", "~/.gradle/wrapper/dists"],
            ["~/.m2/repository"],
        ],
    ),
    toolchain!(
        "swift",
        "SwiftPM caches and Xcode DerivedData",
        "Build products and cached packages can affect other Xcode and SwiftPM builds.",
        manifests: ["Package.swift", "*.xcodeproj", "*.xcworkspace"],
        config: ["~/.swiftpm/configuration", "~/Library/org.swift.swiftpm/configuration"],
        caches: [
            ["$XDG_CACHE_HOME/org.swift.swiftpm", "~/.cache/org.swift.swiftpm", "~/Library/Caches/org.swift.swiftpm"],
            ["~/Library/Developer/Xcode/DerivedData"],
        ],
    ),
    toolchain!(
        "dotnet",
        ".NET and NuGet packages and HTTP cache",
        "Other restores can consume changed packages. SDK tools and NuGet settings are excluded.",
        manifests: [
            "*.sln",
            "*.slnx",
            "*.csproj",
            "*.fsproj",
            "*.vbproj",
            "Directory.Packages.props",
            "NuGet.Config",
            "nuget.config",
        ],
        config: ["~/.nuget/NuGet/NuGet.Config", "~/.config/NuGet/NuGet.Config"],
        caches: [
            ["$NUGET_PACKAGES", "~/.nuget/packages"],
            [
                "$NUGET_HTTP_CACHE_PATH",
                "~/.local/share/NuGet/http-cache",
                "~/.local/share/NuGet/v3-cache",
                "~/Library/Application Support/NuGet/http-cache",
            ],
        ],
    ),
    toolchain!(
        "cpp",
        "C/C++ compiler cache, Conan packages and vcpkg archives",
        "Cached native objects, recipes and libraries can be reused by other builds.",
        manifests: [
            "CMakeLists.txt",
            "meson.build",
            "conanfile.py",
            "conanfile.txt",
            "vcpkg.json",
            "vcpkg-configuration.json",
            "*.vcxproj",
        ],
        config: [
            "~/.config/ccache/ccache.conf",
            "~/Library/Preferences/ccache/ccache.conf",
            "~/.conan2/global.conf",
            "~/.conan2/profiles",
            "vcpkg-configuration.json",
        ],
        caches: [
            ["$CCACHE_DIR", "$XDG_CACHE_HOME/ccache", "~/.cache/ccache", "~/Library/Caches/ccache"],
            ["$CONAN_HOME/p", "~/.conan2/p"],
            ["~/.conan/data"],
            ["$VCPKG_DEFAULT_BINARY_CACHE", "$XDG_CACHE_HOME/vcpkg/archives", "~/.cache/vcpkg/archives"],
        ],
    ),
    toolchain!(
        "ruby",
        "RubyGems specifications, gem downloads and Bundler cache",
        "Changes affect future gem installs. This excludes installed gems and executable shims.",
        manifests: ["Gemfile", "Gemfile.lock", "gems.rb", "*.gemspec"],
        config: ["~/.gemrc", "~/.bundle/config", "$BUNDLE_USER_HOME/config"],
        caches: [
            ["$GEM_SPEC_CACHE", "~/.gem/specs", "~/.cache/gem/specs"],
            ["$GEM_HOME/cache"],
            ["$BUNDLE_USER_CACHE", "$BUNDLE_USER_HOME/cache", "~/.bundle/cache"],
        ],
    ),
    toolchain!(
        "php",
        "Composer download and repository cache",
        "Cached archives and repositories can be shared with other Composer projects.",
        manifests: ["composer.json", "composer.lock"],
        config: ["~/.config/composer/config.json", "~/.composer/config.json"],
        caches: [
            [
                "$COMPOSER_CACHE_DIR",
                "$XDG_CACHE_HOME/composer",
                "~/.cache/composer",
                "~/Library/Caches/composer",
                "~/.composer/cache",
            ],
        ],
    ),
    toolchain!(
        "dart",
        "Dart and Flutter pub package caches",
        "Changes affect other packages. Global pub commands and the Flutter SDK are excluded.",
        manifests: ["pubspec.yaml", "pubspec.lock"],
        config: ["~/.config/dart", "~/.flutter_settings", "pubspec.yaml"],
        caches: [
            ["$PUB_CACHE/hosted", "~/.pub-cache/hosted"],
            ["$PUB_CACHE/hosted-hashes", "~/.pub-cache/hosted-hashes"],
            ["$PUB_CACHE/git", "~/.pub-cache/git"],
            ["$PUB_CACHE/_temp", "~/.pub-cache/_temp"],
        ],
    ),
    toolchain!(
        "android",
        "Android tooling and Gradle caches",
        "Includes Gradle wrapper distributions. The SDK, virtual devices and signing keys are excluded.",
        manifests: ["AndroidManifest.xml"],
        config: [
            "$ANDROID_USER_HOME/adb_usb.ini",
            "~/.android/adb_usb.ini",
            "~/.android/avd",
            "~/.gradle/gradle.properties",
            "local.properties",
        ],
        caches: [
            ["$ANDROID_USER_HOME/cache", "~/.android/cache"],
            ["$ANDROID_USER_HOME/build-cache", "~/.android/build-cache"],
            ["$GRADLE_USER_HOME/caches", "~/.gradle/caches"],
            ["$GRADLE_USER_HOME/wrapper/dists", "~/.gradle/wrapper/dists"],
        ],
    ),
    toolchain!(
        "elixir",
        "Hex packages, Mix installs and Rebar3 cache",
        "Downloaded packages and cached Mix projects can be reused by other builds.",
        manifests: ["mix.exs", "mix.lock", "rebar.config", "rebar.lock"],
        config: ["~/.hex/hex.config", "~/.mix/config.exs", "~/.config/rebar3/rebar.config"],
        caches: [
            ["$HEX_HOME/packages", "~/.hex/packages", "~/.cache/hex/packages"],
            ["$MIX_INSTALL_DIR", "~/.cache/mix/installs", "~/Library/Caches/mix/installs"],
            ["$XDG_CACHE_HOME/rebar3", "~/.cache/rebar3", "~/Library/Caches/rebar3"],
        ],
    ),
    toolchain!(
        "haskell",
        "Cabal package caches, store and Stack Pantry",
        "Other builds may use these compiled packages and indexes. Compiler installations are excluded.",
        manifests: ["*.cabal", "cabal.project", "stack.yaml", "stack.yaml.lock"],
        config: ["~/.config/cabal/config", "~/.cabal/config", "~/.stack/config.yaml"],
        caches: [
            ["$CABAL_DIR/packages", "$XDG_CACHE_HOME/cabal/packages", "~/.cache/cabal/packages", "~/.cabal/packages"],
            ["$CABAL_DIR/store", "$XDG_STATE_HOME/cabal/store", "~/.local/state/cabal/store", "~/.cabal/store"],
            ["$STACK_ROOT/pantry", "~/.stack/pantry"],
        ],
    ),
    toolchain!(
        "zig",
        "Zig global build cache",
        "Compiled objects and fetched packages can affect other Zig projects.",
        manifests: ["build.zig", "build.zig.zon"],
        config: ["build.zig", "build.zig.zon"],
        caches: [["$ZIG_GLOBAL_CACHE_DIR", "$XDG_CACHE_HOME/zig", "~/.cache/zig", "~/Library/Caches/zig"]],
    ),
    toolchain!(
        "deno",
        "Deno dependency and compilation cache",
        "Other Deno runs may reuse changed modules and compiled code.",
        manifests: ["deno.json", "deno.jsonc", "deno.lock"],
        config: ["deno.json", "deno.jsonc"],
        caches: [["$DENO_DIR", "$XDG_CACHE_HOME/deno", "~/.cache/deno", "~/Library/Caches/deno"]],
    ),
    toolchain!(
        "r",
        "R renv package cache",
        "Other renv projects may link to packages in this directory.",
        manifests: ["renv.lock", "*.Rproj", "renv/activate.R"],
        config: ["~/.Rprofile", "~/.Renviron", "renv/settings.json"],
        caches: [
            [
                "$RENV_PATHS_CACHE",
                "$RENV_PATHS_ROOT/cache",
                "$R_USER_CACHE_DIR/R/renv/cache",
                "$XDG_CACHE_HOME/R/renv/cache",
                "~/.cache/R/renv/cache",
                "~/Library/Caches/org.R-project.R/R/renv/cache",
            ],
        ],
    ),
    toolchain!(
        "julia",
        "Julia package, artifact and precompilation caches",
        "Changes affect packages in the user depot. Startup code and named environments are excluded.",
        manifests: ["Project.toml", "JuliaProject.toml", "JuliaManifest.toml"],
        config: ["~/.julia/config/startup.jl", "~/.julia/environments"],
        caches: [
            ["$JULIA_DEPOT_PATH/packages", "~/.julia/packages"],
            ["$JULIA_DEPOT_PATH/artifacts", "~/.julia/artifacts"],
            ["$JULIA_DEPOT_PATH/compiled", "~/.julia/compiled"],
            ["$JULIA_DEPOT_PATH/registries", "~/.julia/registries"],
            ["$JULIA_DEPOT_PATH/clones", "~/.julia/clones"],
            ["$JULIA_DEPOT_PATH/scratchspaces", "~/.julia/scratchspaces"],
        ],
    ),
    toolchain!(
        "scala",
        "sbt boot, Ivy and Coursier caches",
        "Other projects may execute cached sbt and dependency code.",
        manifests: ["build.sbt", "build.sc", "project/build.properties"],
        config: ["~/.sbt/1.0", "~/.sbt/repositories", "~/.ivy2/ivysettings.xml"],
        caches: [
            ["~/.sbt/boot"],
            ["~/.ivy2/cache"],
            [
                "$COURSIER_CACHE",
                "$XDG_CACHE_HOME/coursier/v1",
                "~/.cache/coursier/v1",
                "~/Library/Caches/Coursier/v1",
            ],
        ],
    ),
    toolchain!(
        "clojure",
        "Clojure CLI and Leiningen dependency caches",
        "Git checkouts, classpaths and Maven artifacts can affect other JVM projects.",
        manifests: ["deps.edn", "project.clj", "bb.edn"],
        config: ["~/.clojure/deps.edn", "~/.lein/profiles.clj"],
        caches: [["~/.m2/repository"], ["~/.gitlibs"], ["~/.clojure/.cpcache"]],
    ),
    toolchain!(
        "lua",
        "LuaRocks download cache",
        "Changes can affect future installs. The user rocks tree and binaries are excluded.",
        manifests: ["*.rockspec", "luarocks.lock"],
        config: ["~/.config/luarocks/config.lua", "~/.luarocks/config.lua"],
        caches: [["$XDG_CACHE_HOME/luarocks", "~/.cache/luarocks"]],
    ),
];

#[must_use]
pub fn preset(name: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.name == name.trim())
}

/// For each cache, select the first nonempty override, or use its default candidates.
/// An unusable override must not grant access to an unrelated default directory.
fn selected(group: &'static [&'static str], use_env: bool) -> &'static [&'static str] {
    for (i, raw) in group.iter().enumerate() {
        let Some(name) = variable(raw) else {
            return &group[i..];
        };
        if use_env
            && std::env::var_os(name).is_some_and(|v| !v.is_empty() || name == "JULIA_DEPOT_PATH")
        {
            return &group[i..=i];
        }
    }
    &[]
}

fn variable(raw: &str) -> Option<&str> {
    raw.strip_prefix('$')
        .map(|suffix| suffix.split('/').next().unwrap_or_default())
}

// Path lists use their first location for writes. Do not grant any later search roots.
fn expand_cache(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(name @ ("GOPATH" | "JULIA_DEPOT_PATH")) = variable(raw) {
        let paths = std::env::var_os(name)?;
        let first = std::env::split_paths(&paths).next()?;
        let (_, suffix) = raw.split_once('/')?;
        return first.is_absolute().then(|| first.join(suffix));
    }
    super::expand(raw, home)
}

/// Resolve the active cache for each tool without falling back after an invalid override.
/// Include the variable name in diagnostics, never its raw value.
pub(super) fn preset_paths<'a>(
    p: &'a Preset,
    home: Option<&'a Path>,
    problems: &'a mut Vec<String>,
) -> impl Iterator<Item = PathBuf> + 'a {
    let use_env = home.is_some() && home == crate::env::home_dir().as_deref();
    p.caches
        .iter()
        .flat_map(move |group| selected(group, use_env))
        .filter_map(move |raw| {
            let path = expand_cache(raw, home);
            if let Some(var) = variable(raw)
                && path.as_ref().is_none_or(|dir| !dir.is_dir())
            {
                problems.push(format!(
                    "preset {} skipped {raw}. Check that ${var} selects an existing absolute cache directory.",
                    p.name
                ));
            }
            path
        })
}

/// Pass only known location variables associated with approved cache paths.
pub(crate) fn cache_environment(
    roots: &[PathBuf],
) -> std::collections::BTreeMap<&'static str, PathBuf> {
    let mut env = std::collections::BTreeMap::new();
    if roots.is_empty() {
        return env;
    }
    let home = crate::env::home_dir();
    for group in PRESETS.iter().flat_map(|p| p.caches) {
        for raw in selected(group, true) {
            if let Some(name) = variable(raw)
                && !env.contains_key(name)
                && let Some(path) = expand_cache(raw, home.as_deref())
                && let Ok(canonical) = path.canonicalize()
                && roots.contains(&canonical)
                && let Some(base) = std::env::var_os(name)
            {
                env.insert(name, PathBuf::from(base));
            }
        }
    }
    env
}
