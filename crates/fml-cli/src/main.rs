//! `fml`: format and check FHIR Mapping Language files.

mod suite;

use std::collections::HashMap;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use fml_check::{CoreDefinitions, PackageDefinitions, Release};
use fml_engine::{
    ConceptMapSet, DebugReport, Engine, FhirPathExpressions, MapSet, debug_parameters,
};
use fml_model::model::StructureMap;
use fml_model::{Locations, Span};
use fml_syntax::{Diagnostic, FormatError, FormatOptions, LineIndex, Severity, format, parse};
use octofhir_canonical_manager::{CanonicalManager, FcmConfig};

#[derive(Parser)]
#[command(name = "fml", version, about = "FHIR Mapping Language tools")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Format FML files in place.
    Fmt {
        /// Files or directories; `-` reads standard input and writes standard output.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Report files that are not formatted instead of rewriting them.
        #[arg(long)]
        check: bool,
        /// Spaces per indentation level.
        #[arg(long, default_value_t = 2)]
        indent: usize,
        /// Indent with tabs.
        #[arg(long)]
        tabs: bool,
    },
    /// Report syntax errors and type errors.
    Check {
        /// Files or directories.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
        /// FHIR release that unversioned core URLs refer to: r4, r4b, r5 or r6.
        #[arg(long, default_value = "r5", value_parser = parse_release)]
        fhir: Release,
        /// Check syntax only.
        #[arg(long)]
        syntax_only: bool,
        /// FHIR packages with more definitions (profiles, extensions, logical models): a
        /// folder, or `name@version` to install from the package registry.
        #[arg(long = "package")]
        packages: Vec<String>,
    },
    /// Print the syntax tree of a file.
    Parse { path: PathBuf },
    /// Compile an FML file to a StructureMap (JSON).
    Compile {
        path: PathBuf,
        /// Write the StructureMap here instead of standard output.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// FHIR release of the StructureMap: r4 and r4b write the R4 form, r5 and r6 the R5 one.
        #[arg(long, default_value = "r5", value_parser = parse_release)]
        fhir: Release,
    },
    /// Run a map (FML or StructureMap JSON) over a FHIR JSON input, or XML of a logical model
    /// whose definitions a `--package` brings (CDA, say).
    Run {
        map: PathBuf,
        input: PathBuf,
        /// Write the result here instead of standard output.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// FHIR release of the input and output: r4, r4b, r5 or r6.
        #[arg(long, default_value = "r5", value_parser = parse_release)]
        fhir: Release,
        /// Maps to import groups from, and ConceptMaps for translate(): files or directories of
        /// FML, StructureMap JSON and ConceptMap JSON.
        #[arg(long = "maps")]
        maps: Vec<PathBuf>,
        /// Write a debug trace instead of the result: the Parameters `$transform` returns with
        /// `debug=true` (the result, the trace events and, on failure, an OperationOutcome).
        #[arg(long)]
        debug: bool,
        /// Write a collection Bundle of the target and the resources the map produced.
        #[arg(long)]
        bundle: bool,
        /// FHIR packages with definitions, StructureMaps and ConceptMaps: a folder, or
        /// `name@version` to install from the package registry.
        #[arg(long = "package")]
        packages: Vec<String>,
        /// Write the result as JSON or XML. By default XML when the map's target is a logical
        /// model with an XML form, JSON otherwise.
        #[arg(long, value_enum)]
        output_format: Option<DataFormat>,
        /// FHIR server base URL for resolve() and %server. Enables server access,
        /// including writes through %server; only use with trusted maps.
        #[arg(long, value_parser = parse_server_url)]
        server_url: Option<url::Url>,
    },
    /// Test mappings against expected JSON and FHIRPath assertions.
    Test(suite::Options),
    /// Read XML of a logical model into JSON, or write JSON of one as XML.
    Xml {
        #[command(subcommand)]
        action: XmlAction,
    },
    /// Print a StructureMap (JSON) as FML.
    Print {
        path: PathBuf,
        /// Write the FML here instead of standard output.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Run the language server over standard input and output, for editors.
    #[cfg(feature = "lsp")]
    Lsp {
        /// FHIR release that unversioned core URLs refer to: r4, r4b, r5 or r6.
        #[arg(long, default_value = "r5", value_parser = parse_release)]
        fhir: Release,
        /// FHIR packages with more definitions: a folder, or `name@version`.
        #[arg(long = "package")]
        packages: Vec<String>,
    },
}

#[derive(Subcommand)]
enum XmlAction {
    /// XML → the JSON maps run on, with what could not be read reported on standard error.
    Read {
        input: PathBuf,
        /// The root's type (canonical URL or name, `Type.element` for a fragment); by default
        /// the type whose root element name matches.
        #[arg(long)]
        root: Option<String>,
        /// Packages with the model's StructureDefinitions.
        #[arg(long = "package", required = true)]
        packages: Vec<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// JSON of a logical model → XML.
    Write {
        input: PathBuf,
        /// The root's type (canonical URL or name, `Type.element` for a fragment).
        #[arg(long)]
        root: String,
        #[arg(long = "package", required = true)]
        packages: Vec<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum DataFormat {
    Json,
    Xml,
}

#[derive(Clone, Copy, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Fmt {
            paths,
            check,
            indent,
            tabs,
        } => fmt(
            &paths,
            check,
            &FormatOptions {
                indent_width: indent,
                use_tabs: tabs,
            },
        ),
        Command::Check {
            paths,
            format,
            fhir,
            syntax_only,
            packages,
        } => {
            if syntax_only {
                check(&paths, format, None)
            } else {
                match definitions_with(fhir, &packages) {
                    Ok((definitions, _)) => check(&paths, format, Some(&definitions)),
                    Err(error) => Err(error),
                }
            }
        }
        Command::Parse { path } => dump(&path),
        Command::Compile { path, output, fhir } => compile(&path, output.as_deref(), fhir),
        Command::Print { path, output } => print(&path, output.as_deref()),
        Command::Run {
            map,
            input,
            output,
            fhir,
            maps,
            debug,
            bundle,
            packages,
            output_format,
            server_url,
        } => run(
            &map,
            &input,
            output.as_deref(),
            fhir,
            &maps,
            &packages,
            RunOptions {
                debug,
                bundle,
                format: output_format,
                server_url,
            },
        ),
        Command::Test(options) => suite::run(options),
        Command::Xml { action } => xml(action),
        #[cfg(feature = "lsp")]
        Command::Lsp { fhir, packages } => lsp(fhir, &packages),
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(2)
        }
    }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[cfg(feature = "lsp")]
fn lsp(release: Release, packages: &[String]) -> Result<ExitCode> {
    let (definitions, _) = definitions_with(release, packages)?;
    let server = fml_lsp::Server::new(std::sync::Arc::new(definitions));
    let code = fml_lsp::run_stdio(server)?;
    Ok(if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Expands directories to the `.fml` and `.map` files inside them.
fn files(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for path in paths {
        if path.is_dir() {
            walk(path, &mut out)?;
        } else if path.exists() {
            out.push(path.clone());
        } else {
            return Err(format!("{}: no such file or directory", path.display()).into());
        }
    }
    Ok(out)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') || name == "node_modules" || name == "target" {
            continue;
        }
        if path.is_dir() {
            walk(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "fml" || e == "map") {
            out.push(path);
        }
    }
    Ok(())
}

fn fmt(paths: &[PathBuf], check: bool, options: &FormatOptions) -> Result<ExitCode> {
    if paths.len() == 1 && paths[0] == Path::new("-") {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        return match format(&text, options) {
            Ok(formatted) => {
                std::io::stdout().write_all(formatted.as_bytes())?;
                Ok(ExitCode::SUCCESS)
            }
            Err(error) => {
                report_format_error(Path::new("<stdin>"), &text, &error);
                Ok(ExitCode::FAILURE)
            }
        };
    }
    let mut failed = false;
    let mut unformatted = 0;
    let mut changed = 0;
    for path in files(paths)? {
        let text = std::fs::read_to_string(&path)?;
        match format(&text, options) {
            Ok(formatted) if formatted == text => {}
            Ok(_) if check => {
                println!("{}", path.display());
                unformatted += 1;
            }
            Ok(formatted) => {
                std::fs::write(&path, formatted)?;
                changed += 1;
            }
            Err(error) => {
                report_format_error(&path, &text, &error);
                failed = true;
            }
        }
    }
    if check && unformatted > 0 {
        eprintln!("{unformatted} file(s) need formatting");
    } else if changed > 0 {
        eprintln!("formatted {changed} file(s)");
    }
    Ok(if failed || unformatted > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn report_format_error(path: &Path, text: &str, error: &FormatError) {
    match error {
        FormatError::Syntax(diagnostics) => {
            let mut stderr = std::io::stderr();
            let color = stderr.is_terminal();
            for diagnostic in diagnostics {
                let _ = render(&mut stderr, path, text, diagnostic, color);
            }
        }
        FormatError::Unstable(_) => eprintln!("{}: {error}", path.display()),
    }
}

fn parse_release(name: &str) -> std::result::Result<Release, String> {
    Release::parse(name)
        .ok_or_else(|| format!("unknown FHIR release `{name}`; use r4, r4b, r5 or r6"))
}

/// The core definitions of a release, with the StructureDefinitions of `packages` in front, and
/// the resources of those packages (for the StructureMaps and ConceptMaps in them).
fn definitions_with(
    release: Release,
    packages: &[String],
) -> Result<(PackageDefinitions<CoreDefinitions>, Vec<Resource>)> {
    let mut definitions = PackageDefinitions::new(CoreDefinitions::new(release));
    let mut resources = Vec::new();
    for package in packages {
        for resource in package_resources(package)? {
            if let Err(problem) = definitions.add(&resource.json) {
                eprintln!("warning: {}: {problem}", resource.origin);
            }
            resources.push(resource);
        }
    }
    Ok((definitions, resources))
}

/// A resource read from a package, with where it came from for messages.
struct Resource {
    origin: String,
    json: serde_json::Value,
}

/// The resource types the tools use from a package.
const PACKAGE_TYPES: [&str; 3] = ["StructureDefinition", "StructureMap", "ConceptMap"];

/// The StructureDefinitions, StructureMaps and ConceptMaps of a package: a folder (or its
/// `package` subfolder), or `name@version` from the local package store, installed from the
/// package registry when it is not there yet.
fn package_resources(spec: &str) -> Result<Vec<Resource>> {
    let path = Path::new(spec);
    if path.is_dir() {
        let inner = path.join("package");
        let folder = if inner.is_dir() {
            inner
        } else {
            path.to_path_buf()
        };
        return folder_resources(&folder);
    }
    let Some((name, version)) = spec.split_once('@') else {
        return Err(format!("`{spec}` is neither a folder nor name@version").into());
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))?;
    let folder = runtime.block_on(async {
        let config = FcmConfig::load().await.map_err(|e| e.to_string())?;
        let manager = CanonicalManager::new(config)
            .await
            .map_err(|e| e.to_string())?;
        let installed = manager.list_packages().await.map_err(|e| e.to_string())?;
        if !installed.iter().any(|p| p == spec) {
            manager
                .install_package(name, version)
                .await
                .map_err(|e| format!("cannot install {spec}: {e}"))?;
        }
        manager
            .package_dir(name, version)
            .await
            .map_err(|e| format!("{spec}: {e}"))
    })?;
    folder_resources(&folder.join("package"))
}

/// The StructureDefinitions, StructureMaps and ConceptMaps among the JSON files of a folder.
fn folder_resources(folder: &Path) -> Result<Vec<Resource>> {
    let mut resources = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path)?)
        else {
            continue;
        };
        if json["resourceType"]
            .as_str()
            .is_some_and(|t| PACKAGE_TYPES.contains(&t))
        {
            resources.push(Resource {
                origin: path.display().to_string(),
                json,
            });
        }
    }
    Ok(resources)
}

fn check(
    paths: &[PathBuf],
    output: OutputFormat,
    definitions: Option<&dyn fml_check::Definitions>,
) -> Result<ExitCode> {
    let mut errors = 0;
    let mut files_checked = 0;
    let mut json = Vec::new();
    let mut stdout = std::io::stdout();
    let color = stdout.is_terminal();
    for path in files(paths)? {
        let text = std::fs::read_to_string(&path)?;
        files_checked += 1;
        let parse = parse(&text);
        let index = LineIndex::new(&text);
        let mut diagnostics = parse.diagnostics().to_vec();
        if let Some(definitions) = &definitions
            && !parse.has_errors()
        {
            diagnostics.extend(fml_check::check(&parse.tree(), *definitions));
        }
        for diagnostic in &diagnostics {
            if diagnostic.severity == Severity::Error {
                errors += 1;
            }
            match output {
                OutputFormat::Text => render(&mut stdout, &path, &text, diagnostic, color)?,
                OutputFormat::Json => {
                    let start = index.line_col(&text, diagnostic.range.start());
                    let end = index.line_col(&text, diagnostic.range.end());
                    json.push(serde_json::json!({
                        "file": path.display().to_string(),
                        "severity": severity_name(diagnostic.severity),
                        "message": diagnostic.message,
                        "start": { "line": start.line + 1, "column": start.col_utf16 + 1 },
                        "end": { "line": end.line + 1, "column": end.col_utf16 + 1 },
                    }));
                }
            }
        }
    }
    match output {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&json)?),
        OutputFormat::Text => {
            eprintln!("checked {files_checked} file(s): {errors} error(s)");
        }
    }
    Ok(if errors > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn compile(path: &Path, output: Option<&Path>, release: Release) -> Result<ExitCode> {
    let text = std::fs::read_to_string(path)?;
    let compiled = fml_model::compile(&text);
    let mut stderr = std::io::stderr();
    let color = stderr.is_terminal();
    for diagnostic in &compiled.diagnostics {
        render(&mut stderr, path, &text, diagnostic, color)?;
    }
    if compiled.has_errors() {
        return Ok(ExitCode::FAILURE);
    }
    let json = match release {
        Release::R4 | Release::R4B => {
            let r4 = fml_model::to_r4(&compiled.map);
            for dropped in &r4.dropped {
                eprintln!("warning: R4 cannot express {dropped}");
            }
            r4.json
        }
        Release::R5 | Release::R6 => serde_json::to_value(&compiled.map)?,
    };
    write_output(output, &(serde_json::to_string_pretty(&json)? + "\n"))?;
    Ok(ExitCode::SUCCESS)
}

fn print(path: &Path, output: Option<&Path>) -> Result<ExitCode> {
    let text = std::fs::read_to_string(path)?;
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: not JSON: {e}", path.display()))?;
    let map = fml_model::from_json(json)
        .map_err(|e| format!("{}: not a StructureMap: {e}", path.display()))?;
    if map.resource_type != "StructureMap" {
        return Err(format!(
            "{}: expected a StructureMap, found {}",
            path.display(),
            map.resource_type
        )
        .into());
    }
    write_output(output, &fml_model::print(&map))?;
    Ok(ExitCode::SUCCESS)
}

/// Adds a StructureMap or ConceptMap (FHIR JSON) for imports and translate(); other resources
/// are ignored.
fn add_resource(
    maps: &mut MapSet,
    concept_maps: &mut ConceptMapSet,
    json: serde_json::Value,
    origin: &str,
) -> Result<()> {
    match json["resourceType"].as_str() {
        Some("ConceptMap") => {
            concept_maps.add(json);
        }
        Some("StructureMap") => maps.add(
            fml_model::from_json(json).map_err(|e| format!("{origin}: not a StructureMap: {e}"))?,
        ),
        _ => {}
    }
    Ok(())
}

/// The FML text of the maps a run loaded, by canonical URL, for positions in the debug trace.
#[derive(Default)]
struct Sources {
    by_url: HashMap<String, (String, LineIndex, Locations)>,
}

impl Sources {
    fn span(&self, source: Option<&str>, position: &str) -> Option<Span> {
        let (text, index, locations) = self.by_url.get(source.unwrap_or_default())?;
        locations.span(text, index, position)
    }
}

/// A StructureMap from FML or JSON; the text of an FML map goes into `sources`.
fn load_map(path: &Path, sources: &mut Sources) -> Result<fml_model::StructureMap> {
    let text = std::fs::read_to_string(path)?;
    if path.extension().is_some_and(|e| e == "json") {
        let json: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("{}: not JSON: {e}", path.display()))?;
        return Ok(fml_model::from_json(json)
            .map_err(|e| format!("{}: not a StructureMap: {e}", path.display()))?);
    }
    let compiled = fml_model::compile(&text);
    if compiled.has_errors() {
        let mut stderr = std::io::stderr();
        let color = stderr.is_terminal();
        for diagnostic in &compiled.diagnostics {
            render(&mut stderr, path, &text, diagnostic, color)?;
        }
        return Err(format!("{}: the map has errors", path.display()).into());
    }
    let url = compiled.map.url.clone().unwrap_or_default();
    let index = LineIndex::new(&text);
    sources
        .by_url
        .insert(url, (text, index, compiled.locations));
    Ok(compiled.map)
}

/// Execution and output options for `fml run`.
struct RunOptions {
    debug: bool,
    bundle: bool,
    format: Option<DataFormat>,
    server_url: Option<url::Url>,
}

fn parse_server_url(value: &str) -> std::result::Result<url::Url, String> {
    let url = url::Url::parse(value).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("FHIR server URL must use http or https and include a host".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("FHIR server URL must not contain credentials".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("FHIR server URL must not contain a query or fragment".to_owned());
    }
    Ok(url)
}

/// The XML form of the logical models among package resources.
fn xml_model<'a>(resources: impl IntoIterator<Item = &'a serde_json::Value>) -> fml_xml::Model {
    let mut model = fml_xml::Model::new();
    for resource in resources {
        model.add(resource);
    }
    model
}

/// Whether an input is XML: by its extension, or its first character.
fn is_xml(path: &Path, text: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("xml"))
        || text.trim_start().starts_with('<')
}

/// The canonical URL of the type of the first group's parameter in `mode`.
fn parameter_type_url(map: &StructureMap, mode: &str) -> Option<String> {
    let input = map.group.first()?.input.iter().find(|i| i.mode == mode)?;
    let name = input.type_name.as_deref()?;
    map.structure
        .iter()
        .find(|s| s.alias.as_deref() == Some(name))
        .map(|s| s.url.clone())
        .or_else(|| name.contains("://").then(|| name.to_owned()))
}

fn report_xml_issues(origin: &Path, issues: &[fml_xml::Issue]) {
    for issue in issues {
        match issue.position {
            Some(position) => eprintln!(
                "warning: {}:{position}: {}: {}",
                origin.display(),
                issue.path,
                issue.message
            ),
            None => eprintln!("warning: {}: {issue}", origin.display()),
        }
    }
}

fn xml(action: XmlAction) -> Result<ExitCode> {
    let load = |packages: &[String]| -> Result<fml_xml::Model> {
        let mut resources = Vec::new();
        for package in packages {
            resources.extend(package_resources(package)?.into_iter().map(|r| r.json));
        }
        let model = xml_model(&resources);
        if model.is_empty() {
            return Err("the packages define no logical model".into());
        }
        Ok(model)
    };
    match action {
        XmlAction::Read {
            input,
            root,
            packages,
            output,
        } => {
            let model = load(&packages)?;
            let text = std::fs::read_to_string(&input)?;
            let document = fml_xml::read(&text, &model, root.as_deref())
                .map_err(|e| format!("{}: {e}", input.display()))?;
            report_xml_issues(&input, &document.issues);
            write_output(
                output.as_deref(),
                &(serde_json::to_string_pretty(&document.json)? + "\n"),
            )?;
            Ok(ExitCode::SUCCESS)
        }
        XmlAction::Write {
            input,
            root,
            packages,
            output,
        } => {
            let model = load(&packages)?;
            let json: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&input)?)
                    .map_err(|e| format!("{}: not JSON: {e}", input.display()))?;
            let written = fml_xml::write(&json, &model, &root)?;
            report_xml_issues(&input, &written.issues);
            write_output(output.as_deref(), &written.xml)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Shared imports, packages and FHIRPath caches for a suite or a single run.
struct Environment {
    definitions: PackageDefinitions<CoreDefinitions>,
    model: fml_xml::Model,
    maps: MapSet,
    concept_maps: ConceptMapSet,
    runtime: tokio::runtime::Runtime,
    expressions: FhirPathExpressions,
}

impl Environment {
    fn new(
        release: Release,
        imports: &[PathBuf],
        packages: &[String],
        sources: &mut Sources,
    ) -> Result<Self> {
        let (definitions, package_resources) = definitions_with(release, packages)?;
        let model = xml_model(package_resources.iter().map(|r| &r.json));
        let templates = definitions.template_profiles().clone();
        let mut maps = MapSet::new();
        let mut concept_maps = ConceptMapSet::new();
        for resource in package_resources {
            add_resource(
                &mut maps,
                &mut concept_maps,
                resource.json,
                &resource.origin,
            )?;
        }
        for path in imports {
            let candidates = if path.is_dir() {
                let mut found = files(std::slice::from_ref(path))?;
                for entry in std::fs::read_dir(path)? {
                    let entry = entry?.path();
                    if entry.extension().is_some_and(|e| e == "json") {
                        found.push(entry);
                    }
                }
                found.sort();
                found
            } else {
                vec![path.clone()]
            };
            for candidate in candidates {
                // JSON files may hold ConceptMaps for translate() as well as StructureMaps.
                if candidate.extension().is_some_and(|e| e == "json") {
                    let json: serde_json::Value =
                        serde_json::from_str(&std::fs::read_to_string(&candidate)?)
                            .map_err(|e| format!("{}: not JSON: {e}", candidate.display()))?;
                    add_resource(
                        &mut maps,
                        &mut concept_maps,
                        json,
                        &candidate.display().to_string(),
                    )?;
                    continue;
                }
                maps.add(load_map(&candidate, sources)?);
            }
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("cannot start the runtime: {e}"))?;
        let expressions =
            runtime.block_on(FhirPathExpressions::with_templates(release, templates))?;
        Ok(Self {
            definitions,
            model,
            maps,
            concept_maps,
            runtime,
            expressions,
        })
    }

    fn engine(&self) -> Engine<'_, FhirPathExpressions> {
        Engine::new(&self.definitions, self.expressions.clone())
            .with_maps(&self.maps)
            .with_concept_maps(&self.concept_maps)
    }

    fn read_input(&self, structure_map: &StructureMap, input: &Path) -> Result<serde_json::Value> {
        let model = &self.model;
        let text = std::fs::read_to_string(input)?;
        let source: serde_json::Value = if is_xml(input, &text) {
            if model.is_empty() {
                return Err(format!(
                    "{}: XML input needs the logical model's definitions (--package)",
                    input.display()
                )
                .into());
            }
            let root = parameter_type_url(structure_map, "source").filter(|u| model.contains(u));
            let document = fml_xml::read(&text, model, root.as_deref())
                .map_err(|e| format!("{}: {e}", input.display()))?;
            report_xml_issues(input, &document.issues);
            document.json
        } else {
            serde_json::from_str(&text)
                .map_err(|e| format!("{}: not JSON: {e}", input.display()))?
        };
        Ok(source)
    }
}

fn output_json(
    target: serde_json::Value,
    produced: Vec<serde_json::Value>,
    bundle: bool,
) -> serde_json::Value {
    if bundle {
        let entries = std::iter::once(target)
            .chain(produced)
            .map(|resource| {
                let mut entry = serde_json::json!({});
                entry["resource"] = resource;
                entry
            })
            .collect();
        let mut result = serde_json::json!({
            "resourceType": "Bundle",
            "type": "collection",
        });
        result["entry"] = serde_json::Value::Array(entries);
        return result;
    }
    if !produced.is_empty() {
        eprintln!(
            "warning: the map produced {} more resource(s) outside the target",
            produced.len()
        );
    }
    target
}

fn run(
    map: &Path,
    input: &Path,
    output: Option<&Path>,
    release: Release,
    imports: &[PathBuf],
    packages: &[String],
    how: RunOptions,
) -> Result<ExitCode> {
    let mut sources = Sources::default();
    let structure_map = load_map(map, &mut sources)?;
    let mut env = Environment::new(release, imports, packages, &mut sources)?;
    let source = env.read_input(&structure_map, input)?;
    if let Some(url) = &how.server_url {
        let provider = octofhir_fhir_model::HttpServerProvider::new(url.to_string())
            .map_err(|e| e.to_string())?;
        env.expressions = env
            .expressions
            .with_server_provider(std::sync::Arc::new(provider));
    }
    let result = env.runtime.block_on(
        env.engine()
            .with_trace(how.debug)
            .transform(&structure_map, &source),
    );
    let transformed = match result {
        Ok(transformed) => transformed,
        Err(error) => {
            if how.debug
                && let Some(trace) = &error.trace
            {
                let report = DebugReport {
                    result: None,
                    trace,
                    error: Some(&error),
                    warnings: &[],
                };
                let parameters =
                    debug_parameters(&report, &|source, position| sources.span(source, position));
                write_output(output, &(serde_json::to_string_pretty(&parameters)? + "\n"))?;
            }
            eprintln!("error: {error}");
            return Ok(ExitCode::FAILURE);
        }
    };
    for message in &transformed.log {
        eprintln!("log: {message}");
    }
    for warning in &transformed.warnings {
        eprintln!("warning: {warning}");
    }
    let mut result = output_json(transformed.target, transformed.produced, how.bundle);
    if how.debug
        && let Some(trace) = &transformed.trace
    {
        let report = DebugReport {
            result: Some(&result),
            trace,
            error: None,
            warnings: &transformed.warnings,
        };
        result = debug_parameters(&report, &|source, position| sources.span(source, position));
    }
    let model = &env.model;
    let target_xml = parameter_type_url(&structure_map, "target").filter(|u| model.contains(u));
    let format = how.format.unwrap_or(match &target_xml {
        Some(_) if !how.debug && !how.bundle => DataFormat::Xml,
        _ => DataFormat::Json,
    });
    if format == DataFormat::Xml {
        let root = target_xml.ok_or("the map's target is not a logical model with an XML form")?;
        let written = fml_xml::write(&result, model, &root)?;
        report_xml_issues(Path::new("<result>"), &written.issues);
        write_output(output, &written.xml)?;
        return Ok(ExitCode::SUCCESS);
    }
    write_output(output, &(serde_json::to_string_pretty(&result)? + "\n"))?;
    Ok(ExitCode::SUCCESS)
}

fn write_output(output: Option<&Path>, text: &str) -> Result<()> {
    match output {
        Some(path) => std::fs::write(path, text)?,
        None => std::io::stdout().write_all(text.as_bytes())?,
    }
    Ok(())
}

fn dump(path: &Path) -> Result<ExitCode> {
    let text = std::fs::read_to_string(path)?;
    let parse = parse(&text);
    println!("{:#?}", parse.syntax());
    let mut stderr = std::io::stderr();
    let color = stderr.is_terminal();
    for diagnostic in parse.diagnostics() {
        render(&mut stderr, path, &text, diagnostic, color)?;
    }
    Ok(if parse.has_errors() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    }
}

/// Writes a diagnostic with the offending source line and a caret underline.
fn render(
    out: &mut impl Write,
    path: &Path,
    text: &str,
    diagnostic: &Diagnostic,
    color: bool,
) -> std::io::Result<()> {
    let index = LineIndex::new(text);
    let start = index.line_col(text, diagnostic.range.start());
    let line_text = text
        .lines()
        .nth(start.line as usize)
        .unwrap_or("")
        .trim_end_matches('\r');
    let (accent, bold, reset) = if !color {
        ("", "", "")
    } else if diagnostic.severity == Severity::Error {
        ("\x1b[31m", "\x1b[1m", "\x1b[0m")
    } else {
        ("\x1b[33m", "\x1b[1m", "\x1b[0m")
    };
    let column = start.col as usize;
    let width = usize::from(diagnostic.range.len())
        .min(line_text.len().saturating_sub(column))
        .max(1);
    let indent: String = line_text[..column.min(line_text.len())]
        .chars()
        .map(|c| if c == '\t' { '\t' } else { ' ' })
        .collect();
    let number = (start.line + 1).to_string();
    let gutter = " ".repeat(number.len());
    writeln!(
        out,
        "{accent}{bold}{}{reset}{bold}: {}{reset}",
        severity_name(diagnostic.severity),
        diagnostic.message
    )?;
    writeln!(
        out,
        "{gutter}--> {}:{}:{}",
        path.display(),
        start.line + 1,
        start.col_utf16 + 1
    )?;
    writeln!(out, "{gutter} |")?;
    writeln!(out, "{number} | {line_text}")?;
    writeln!(
        out,
        "{gutter} | {indent}{accent}{}{reset}",
        "^".repeat(width)
    )?;
    writeln!(out)
}
