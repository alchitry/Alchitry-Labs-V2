use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use alchitry_diagnostics::{Diagnostic, Origin, Severity};
use alchitry_project::{CompletionKind, PythonChecker, PythonCompletion, PythonSource, TEST_DIR};
use alchitry_toolchain::{Platform, Profile, Toolchain, TyBinary, locate_ty};
use serde_json::{Value, json};
use text_size::{TextRange, TextSize};
use url::Url;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const COMPLETION_TIMEOUT: Duration = Duration::from_secs(2);
const TY_DIAGNOSTIC_CODE: &str = "PYTY";

pub struct TyChecker {
    binary: Option<TyBinary>,
    process: Option<TyProcess>,
    cacheable: bool,
}

impl TyChecker {
    pub fn new() -> Self {
        Self {
            binary: None,
            process: None,
            cacheable: true,
        }
    }

    pub fn from_environment() -> Option<Self> {
        Some(Self {
            binary: Some(locate_ty()?),
            process: None,
            cacheable: true,
        })
    }

    fn refresh_binary(&mut self) -> Result<PathBuf, String> {
        let Some(binary) = locate_ty() else {
            self.binary = None;
            self.process = None;
            return Err("ty was not found".to_owned());
        };
        if self.binary.as_ref().map(|current| &current.path) != Some(&binary.path) {
            self.process = None;
        }
        let path = binary.path.clone();
        self.binary = Some(binary);
        Ok(path)
    }

    fn check_files(&mut self, files: &[PythonSource]) -> Result<Vec<Diagnostic>, String> {
        let binary = self.refresh_binary()?;
        let package_path = crate::python_package_dir().ok();
        let site_packages = simulation_site_packages();
        let mut extra_paths = Vec::new();
        if let Some(path) = package_path {
            extra_paths.push(path);
        }
        if let Some(path) = &site_packages {
            extra_paths.push(path.clone());
        }
        let cocotb_available = site_packages
            .as_ref()
            .is_some_and(|path| path.join("cocotb").is_dir());

        let desired_workspace = workspace_root(files);
        if self.process.as_ref().is_some_and(|process| {
            process.workspace_root != desired_workspace || process.extra_paths != extra_paths
        }) {
            self.process = None;
        }
        let mut last_error = None;
        for _ in 0..2 {
            if self.process.is_none() {
                self.process = Some(TyProcess::start(&binary, files, &extra_paths)?);
            }
            match self
                .process
                .as_mut()
                .expect("ty process was started")
                .check_files(files, cocotb_available)
            {
                Ok(diagnostics) => return Ok(diagnostics),
                Err(error) => {
                    last_error = Some(error);
                    self.process = None;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| "ty server failed".to_owned()))
    }

    fn complete(
        &mut self,
        files: &[PythonSource],
        file_id: alchitry_diagnostics::FileId,
        offset: TextSize,
    ) -> Result<Vec<PythonCompletion>, String> {
        let binary = self.refresh_binary()?;
        let package_path = crate::python_package_dir().ok();
        let site_packages = simulation_site_packages();
        let mut extra_paths = Vec::new();
        if let Some(path) = package_path {
            extra_paths.push(path);
        }
        if let Some(path) = site_packages {
            extra_paths.push(path);
        }

        let file = files
            .iter()
            .find(|file| file.id == file_id)
            .ok_or_else(|| "Python completion file is not in the workspace".to_owned())?;
        let desired_workspace = workspace_root(files);
        if self.process.as_ref().is_some_and(|process| {
            process.workspace_root != desired_workspace || process.extra_paths != extra_paths
        }) {
            self.process = None;
        }
        let mut last_error = None;
        for _ in 0..2 {
            if self.process.is_none() {
                self.process = Some(TyProcess::start(&binary, files, &extra_paths)?);
            }
            let process = self.process.as_mut().expect("ty process was started");
            match process
                .sync_files(files)
                .and_then(|()| process.completions(file, offset))
            {
                Ok(completions) => return Ok(completions),
                Err(error) => {
                    last_error = Some(error);
                    self.process = None;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| "ty server failed".to_owned()))
    }
}

impl Default for TyChecker {
    fn default() -> Self {
        Self::new()
    }
}

impl PythonChecker for TyChecker {
    fn check(&mut self, files: &[PythonSource]) -> Vec<Diagnostic> {
        if files.is_empty() {
            self.cacheable = true;
            return Vec::new();
        }
        match self.check_files(files) {
            Ok(diagnostics) => {
                self.cacheable = true;
                diagnostics
            }
            Err(_) => {
                self.cacheable = false;
                Vec::new()
            }
        }
    }

    fn completions(
        &mut self,
        files: &[PythonSource],
        file: alchitry_diagnostics::FileId,
        offset: TextSize,
    ) -> Vec<PythonCompletion> {
        self.complete(files, file, offset).unwrap_or_default()
    }

    fn cache_results(&self) -> bool {
        self.cacheable
    }
}

fn simulation_site_packages() -> Option<PathBuf> {
    let toolchain = Toolchain::locate().ok()?;
    if !toolchain.has(Profile::Sim) {
        return None;
    }
    let root = &toolchain.installed.root;
    let path = match toolchain.platform.platform {
        Platform::WindowsX64 => root.join("python/Lib/site-packages"),
        _ => root.join("lib/python3.11/site-packages"),
    };
    path.is_dir().then_some(path)
}

struct OpenDocument {
    version: i32,
    text: String,
}

struct TyProcess {
    child: Child,
    stdin: ChildStdin,
    messages: Receiver<Result<Value, String>>,
    next_request_id: i64,
    documents: HashMap<String, OpenDocument>,
    workspace_root: Option<PathBuf>,
    extra_paths: Vec<PathBuf>,
    workspace_uri: Option<String>,
    configuration: Value,
    warmed_up: bool,
}

impl TyProcess {
    fn start(
        binary: &Path,
        files: &[PythonSource],
        extra_paths: &[PathBuf],
    ) -> Result<Self, String> {
        let workspace = workspace_root(files);
        let workspace_uri = workspace.as_deref().and_then(path_uri);
        let mut command = Command::new(binary);
        command
            .arg("server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(workspace) = &workspace
            && workspace.is_dir()
        {
            command.current_dir(workspace);
        }
        if !extra_paths.is_empty()
            && let Ok(paths) = std::env::join_paths(extra_paths)
        {
            command.env("PYTHONPATH", paths);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("failed to start ty server: {error}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ty server stdin is unavailable".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ty server stdout is unavailable".to_owned())?;
        let (sender, messages) = mpsc::channel();
        thread::Builder::new()
            .name("ty-lsp-reader".to_owned())
            .spawn(move || read_messages(stdout, sender))
            .map_err(|error| format!("failed to start ty response reader: {error}"))?;

        let mut process = Self {
            child,
            stdin,
            messages,
            next_request_id: 1,
            documents: HashMap::new(),
            workspace_root: workspace.clone(),
            extra_paths: extra_paths.to_vec(),
            workspace_uri,
            configuration: json!({
                "environment": {
                    "python-version": "3.11",
                    "extra-paths": extra_paths,
                }
            }),
            warmed_up: false,
        };
        let root_path = workspace
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned());
        let initialization_options = json!({
            "configuration": process.configuration,
            "completions": {
                "autoImport": false,
            },
            "logLevel": "error",
        });
        let workspace_folders = process
            .workspace_uri
            .as_ref()
            .map(|uri| vec![json!({"uri": uri, "name": "alchitry-project"})]);
        let initialize = json!({
            "processId": std::process::id(),
            "clientInfo": {"name": "Alchitry", "version": env!("CARGO_PKG_VERSION")},
            "rootUri": process.workspace_uri,
            "rootPath": root_path,
            "workspaceFolders": workspace_folders,
            "initializationOptions": initialization_options,
            "capabilities": {
                "workspace": {
                    "configuration": true,
                    "workspaceFolders": true,
                },
                "textDocument": {
                    "diagnostic": {
                        "dynamicRegistration": false,
                    },
                    "completion": {
                        "dynamicRegistration": false,
                    },
                },
            },
        });
        let response = process.request("initialize", initialize)?;
        if response.get("error").is_some() {
            return Err(format!("ty initialize failed: {}", response["error"]));
        }
        process.notify("initialized", json!({}))?;
        Ok(process)
    }

    fn check_files(
        &mut self,
        files: &[PythonSource],
        cocotb_available: bool,
    ) -> Result<Vec<Diagnostic>, String> {
        self.sync_files(files)?;

        let mut diagnostics = Vec::new();
        for file in files {
            let uri = path_uri(&file.path).expect("URI was constructed while opening files");
            let response = self.request(
                "textDocument/diagnostic",
                json!({"textDocument": {"uri": uri}}),
            )?;
            if let Some(error) = response.get("error") {
                return Err(format!("ty diagnostic failed: {error}"));
            }
            self.warmed_up = true;
            let Some(items) = response
                .get("result")
                .and_then(|result| result.get("items"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for item in items {
                if !cocotb_available && is_missing_cocotb_import(item) {
                    continue;
                }
                diagnostics.push(convert_diagnostic(file, item));
            }
        }
        Ok(diagnostics)
    }

    fn sync_files(&mut self, files: &[PythonSource]) -> Result<(), String> {
        let mut uris = HashSet::new();
        for file in files {
            let uri = path_uri(&file.path).ok_or_else(|| {
                format!("could not create a file URI for {}", file.path.display())
            })?;
            uris.insert(uri.clone());
            match self.documents.get(&uri) {
                None => {
                    self.notify(
                        "textDocument/didOpen",
                        json!({
                            "textDocument": {
                                "uri": uri,
                                "languageId": "python",
                                "version": 1,
                                "text": file.text,
                            }
                        }),
                    )?;
                    self.documents.insert(
                        uri,
                        OpenDocument {
                            version: 1,
                            text: file.text.clone(),
                        },
                    );
                }
                Some(document) => {
                    if document.text != file.text {
                        let version = document.version + 1;
                        self.notify(
                            "textDocument/didChange",
                            json!({
                                "textDocument": {
                                    "uri": uri,
                                    "version": version,
                                },
                                "contentChanges": [{"text": file.text}],
                            }),
                        )?;
                        let document = self.documents.get_mut(&uri).expect("document exists");
                        document.version = version;
                        document.text.clone_from(&file.text);
                    }
                }
            }
        }
        let closed = self
            .documents
            .keys()
            .filter(|uri| !uris.contains(*uri))
            .cloned()
            .collect::<Vec<_>>();
        for uri in closed {
            self.notify(
                "textDocument/didClose",
                json!({"textDocument": {"uri": uri}}),
            )?;
            self.documents.remove(&uri);
        }
        Ok(())
    }

    fn completions(
        &mut self,
        file: &PythonSource,
        offset: TextSize,
    ) -> Result<Vec<PythonCompletion>, String> {
        let uri = path_uri(&file.path)
            .ok_or_else(|| format!("could not create a file URI for {}", file.path.display()))?;
        let timeout = if self.warmed_up {
            COMPLETION_TIMEOUT
        } else {
            REQUEST_TIMEOUT
        };
        let response = self.request_with_timeout(
            "textDocument/completion",
            json!({
                "textDocument": {"uri": uri},
                "position": offset_to_position(&file.text, offset),
            }),
            timeout,
        )?;
        if let Some(error) = response.get("error") {
            return Err(format!("ty completion failed: {error}"));
        }
        self.warmed_up = true;
        let Some(result) = response.get("result") else {
            return Ok(Vec::new());
        };
        let items = result
            .as_array()
            .or_else(|| result.get("items").and_then(Value::as_array));
        Ok(items.map_or_else(Vec::new, |items| sort_completion_items(items)))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request_with_timeout(method, params, REQUEST_TIMEOUT)
    }

    fn request_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_request_id;
        self.next_request_id += 1;
        write_message(
            &mut self.stdin,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )?;
        loop {
            let message = self
                .messages
                .recv_timeout(timeout)
                .map_err(|error| format!("timed out waiting for ty response: {error}"))??;
            if message.get("method").is_some() {
                self.respond_to_server_request(&message)?;
                continue;
            }
            if message.get("id") == Some(&json!(id)) {
                return Ok(message);
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        write_message(
            &mut self.stdin,
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
        )
    }

    fn respond_to_server_request(&mut self, request: &Value) -> Result<(), String> {
        let Some(id) = request.get("id") else {
            return Ok(());
        };
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let result = match method {
            "workspace/configuration" => {
                let count = request
                    .pointer("/params/items")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                Value::Array((0..count).map(|_| self.configuration.clone()).collect())
            }
            "workspace/workspaceFolders" => self
                .workspace_uri
                .as_ref()
                .map(|uri| json!([{"uri": uri, "name": "alchitry-project"}]))
                .unwrap_or(Value::Null),
            _ => Value::Null,
        };
        write_message(
            &mut self.stdin,
            &json!({"jsonrpc": "2.0", "id": id, "result": result}),
        )
    }
}

impl Drop for TyProcess {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn read_messages(stdout: impl Read, sender: mpsc::Sender<Result<Value, String>>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut content_length = None;
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => return,
                Ok(_) if line == "\r\n" || line == "\n" => break,
                Ok(_) => {
                    if let Some((header, value)) = line.split_once(':')
                        && header.eq_ignore_ascii_case("content-length")
                    {
                        content_length = value.trim().parse::<usize>().ok();
                    }
                }
                Err(error) => {
                    let _ = sender.send(Err(error.to_string()));
                    return;
                }
            }
        }
        let Some(content_length) = content_length else {
            let _ = sender.send(Err(
                "ty sent an LSP message without Content-Length".to_owned()
            ));
            return;
        };
        let mut body = vec![0; content_length];
        if let Err(error) = reader.read_exact(&mut body) {
            let _ = sender.send(Err(error.to_string()));
            return;
        }
        if sender
            .send(serde_json::from_slice(&body).map_err(|error| error.to_string()))
            .is_err()
        {
            return;
        }
    }
}

fn write_message(stdin: &mut ChildStdin, message: &Value) -> Result<(), String> {
    let body = serde_json::to_vec(message).map_err(|error| error.to_string())?;
    write!(stdin, "Content-Length: {}\r\n\r\n", body.len())
        .and_then(|()| stdin.write_all(&body))
        .and_then(|()| stdin.flush())
        .map_err(|error| format!("failed writing to ty server: {error}"))
}

fn workspace_root(files: &[PythonSource]) -> Option<PathBuf> {
    let parent = files.first()?.path.parent()?;
    let root = if parent.file_name().is_some_and(|name| name == TEST_DIR) {
        parent.parent().map(Path::to_path_buf)
    } else {
        Some(parent.to_path_buf())
    };
    root.filter(|path| !path.as_os_str().is_empty())
}

fn path_uri(path: &Path) -> Option<String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    Url::from_file_path(absolute)
        .ok()
        .map(|uri| uri.to_string())
}

fn is_missing_cocotb_import(item: &Value) -> bool {
    let message = item
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let code = item.get("code").and_then(Value::as_str).unwrap_or_default();
    (code.contains("unresolved") || code.contains("import")) && message.contains("cocotb")
}

fn convert_diagnostic(file: &PythonSource, item: &Value) -> Diagnostic {
    let message = item
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("ty reported a Python diagnostic")
        .to_owned();
    let range = item
        .get("range")
        .map(|range| lsp_range_to_text_range(range, &file.text))
        .unwrap_or_else(|| TextRange::empty(TextSize::from(0)));
    let severity = match item.get("severity").and_then(Value::as_u64) {
        Some(2) => Severity::Warning,
        Some(3 | 4) => Severity::Info,
        _ => Severity::Error,
    };
    Diagnostic {
        severity,
        code: TY_DIAGNOSTIC_CODE,
        message,
        file: file.id,
        range,
        labels: Vec::new(),
        notes: Vec::new(),
        origin: Origin::Project,
    }
}

fn lsp_range_to_text_range(range: &Value, text: &str) -> TextRange {
    let start = range
        .get("start")
        .map(|position| position_to_offset(position, text))
        .unwrap_or(0);
    let end = range
        .get("end")
        .map(|position| position_to_offset(position, text))
        .unwrap_or(start)
        .max(start);
    TextRange::new(TextSize::from(start as u32), TextSize::from(end as u32))
}

fn position_to_offset(position: &Value, text: &str) -> usize {
    let line = position.get("line").and_then(Value::as_u64).unwrap_or(0) as usize;
    let target_character = position
        .get("character")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let mut line_start = 0;
    for _ in 0..line {
        let Some(newline) = text[line_start..].find('\n') else {
            return text.len();
        };
        line_start += newline + 1;
    }
    let line_end = text[line_start..]
        .find('\n')
        .map_or(text.len(), |newline| line_start + newline);
    let mut units = 0;
    let mut offset = line_start;
    for current_character in text[line_start..line_end].chars() {
        let next_units = units + current_character.len_utf16();
        if next_units > target_character {
            break;
        }
        units = next_units;
        offset += current_character.len_utf8();
    }
    offset
}

fn offset_to_position(text: &str, offset: TextSize) -> Value {
    let mut cursor = (u32::from(offset) as usize).min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let before_cursor = &text[..cursor];
    let line_start = before_cursor.rfind('\n').map_or(0, |index| index + 1);
    let line = before_cursor[..line_start]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count();
    let character = before_cursor[line_start..].encode_utf16().count();
    json!({"line": line, "character": character})
}

fn convert_completion(item: &Value) -> Option<PythonCompletion> {
    if item
        .get("additionalTextEdits")
        .and_then(Value::as_array)
        .is_some_and(|edits| !edits.is_empty())
    {
        return None;
    }
    let label = item.get("label")?.as_str()?.to_owned();
    let kind = match item.get("kind").and_then(Value::as_u64) {
        Some(2..=4 | 23) => CompletionKind::Global,
        Some(5 | 6 | 10 | 18) => CompletionKind::Signal,
        Some(7 | 8 | 22 | 25) => CompletionKind::Struct,
        Some(9 | 17 | 19) => CompletionKind::Module,
        Some(11 | 12 | 16 | 21) => CompletionKind::Constant,
        Some(13) => CompletionKind::Enum,
        Some(14 | 15 | 24) => CompletionKind::Keyword,
        Some(20) => CompletionKind::EnumMember,
        _ => CompletionKind::Signal,
    };
    let detail = item
        .get("detail")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let insert_text = item
        .get("insertText")
        .and_then(Value::as_str)
        .or_else(|| item.pointer("/textEdit/newText").and_then(Value::as_str))
        .map(str::to_owned);
    Some(PythonCompletion {
        label,
        kind,
        detail,
        insert_text,
    })
}

fn sort_completion_items(items: &[Value]) -> Vec<PythonCompletion> {
    let mut completions = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let completion = convert_completion(item)?;
            let sort_text = item.get("sortText").and_then(Value::as_str);
            Some((sort_text, index, completion))
        })
        .collect::<Vec<_>>();
    completions.sort_by(|(left_sort, left_index, _), (right_sort, right_index, _)| {
        match (left_sort, right_sort) {
            (Some(left), Some(right)) => left.cmp(right).then_with(|| left_index.cmp(right_index)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => left_index.cmp(right_index),
        }
    });
    completions
        .into_iter()
        .map(|(_, _, completion)| completion)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{
        io::Cursor,
        path::{Path, PathBuf},
        sync::mpsc,
    };

    use alchitry_diagnostics::{FileId, Origin, Severity};
    use alchitry_project::{CompletionKind, FileRole, PythonChecker, PythonSource};
    use serde_json::{Value, json};
    use text_size::{TextRange, TextSize};
    use url::Url;

    use super::{
        TyChecker, convert_completion, convert_diagnostic, is_missing_cocotb_import,
        lsp_range_to_text_range, offset_to_position, path_uri, position_to_offset, read_messages,
        sort_completion_items, workspace_root,
    };

    fn python_source(id: u32, path: &str, text: &str) -> PythonSource {
        PythonSource {
            id: FileId(id),
            path: PathBuf::from(path),
            text: text.to_owned(),
            role: FileRole::Test,
        }
    }

    fn framed(body: &str, sep: &str, header_name: &str) -> String {
        format!("{header_name}: {}{sep}{sep}{body}", body.len())
    }

    #[test]
    fn converts_utf16_positions_to_byte_ranges() {
        let text = "π=1\nname = \"value\"\n";
        let offset = position_to_offset(&json!({"line": 1, "character": 7}), text);
        assert_eq!(offset, "π=1\nname = ".len());
        assert_eq!(
            lsp_range_to_text_range(
                &json!({"start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 13}}),
                text
            ),
            TextRange::new(TextSize::from(13), TextSize::from(18))
        );
    }

    #[test]
    fn position_and_range_conversions_clamp_out_of_bounds_and_surrogates() {
        let text = "a\n😀b";
        // Surrogate pair: 😀 takes 2 UTF-16 code units; character=1 lands before it, character=2 after it.
        assert_eq!(
            position_to_offset(&json!({"line": 1, "character": 1}), text),
            2
        );
        assert_eq!(
            position_to_offset(&json!({"line": 1, "character": 2}), text),
            "a\n😀".len()
        );
        // Past end of line and past last line clamp cleanly.
        assert_eq!(
            position_to_offset(&json!({"line": 0, "character": 99}), text),
            1
        );
        assert_eq!(
            position_to_offset(&json!({"line": 10, "character": 0}), text),
            text.len()
        );
        // Inverted range clamps end to start.
        assert_eq!(
            lsp_range_to_text_range(
                &json!({"start": {"line": 1, "character": 3}, "end": {"line": 0, "character": 0}}),
                text
            ),
            TextRange::empty(TextSize::from(text.len() as u32))
        );
        // Mid-char byte offset and past-EOF offset clamp cleanly in offset_to_position.
        assert_eq!(
            offset_to_position(text, TextSize::from(4)), // inside 4-byte 😀 at bytes 2..6
            json!({"line": 1, "character": 0})
        );
        assert_eq!(
            offset_to_position(text, TextSize::from(999)),
            json!({"line": 1, "character": 3})
        );
    }

    #[test]
    fn convert_completion_maps_fields_and_text_edit() {
        let item = convert_completion(&json!({
            "label": "target",
            "kind": 3,
            "detail": "Decorator",
            "textEdit": {"newText": "target"}
        }))
        .unwrap();
        assert_eq!(item.label, "target");
        assert_eq!(item.kind, CompletionKind::Global);
        assert_eq!(item.detail.as_deref(), Some("Decorator"));
        assert_eq!(item.insert_text.as_deref(), Some("target"));
    }

    #[test]
    fn convert_completion_drops_items_with_additional_text_edits() {
        assert!(
            convert_completion(&json!({
                "label": "collections",
                "additionalTextEdits": [{"newText": "import collections\n"}]
            }))
            .is_none()
        );
        // Empty additionalTextEdits array is allowed.
        assert!(
            convert_completion(&json!({
                "label": "ok",
                "additionalTextEdits": []
            }))
            .is_some()
        );
        // Missing label returns None.
        assert!(convert_completion(&json!({"kind": 3})).is_none());
    }

    #[test]
    fn convert_completion_prefers_insert_text_and_maps_kind_buckets() {
        let with_both = convert_completion(&json!({
            "label": "fn_name",
            "insertText": "from_insert",
            "textEdit": {"newText": "from_edit"}
        }))
        .unwrap();
        assert_eq!(with_both.insert_text.as_deref(), Some("from_insert"));

        let cases = [
            (Some(2), CompletionKind::Global),
            (Some(23), CompletionKind::Global),
            (Some(5), CompletionKind::Signal),
            (Some(18), CompletionKind::Signal),
            (Some(7), CompletionKind::Struct),
            (Some(25), CompletionKind::Struct),
            (Some(9), CompletionKind::Module),
            (Some(19), CompletionKind::Module),
            (Some(11), CompletionKind::Constant),
            (Some(21), CompletionKind::Constant),
            (Some(13), CompletionKind::Enum),
            (Some(14), CompletionKind::Keyword),
            (Some(24), CompletionKind::Keyword),
            (Some(20), CompletionKind::EnumMember),
            (Some(99), CompletionKind::Signal),
            (None, CompletionKind::Signal),
        ];
        for (kind_num, expected) in cases {
            let item = match kind_num {
                Some(k) => json!({"label": "x", "kind": k}),
                None => json!({"label": "x"}),
            };
            assert_eq!(
                convert_completion(&item).unwrap().kind,
                expected,
                "kind={kind_num:?}"
            );
        }
    }

    #[test]
    fn sort_completion_items_orders_by_sort_text_then_original_index() {
        let sorted = sort_completion_items(&[
            json!({"label": "later", "sortText": "2"}),
            json!({"label": "first_a", "sortText": "1"}),
            json!({"label": "original-first"}),
            json!({"label": "first_b", "sortText": "1"}),
            json!({"label": "original-second"}),
        ]);
        assert_eq!(
            sorted
                .iter()
                .map(|completion| completion.label.as_str())
                .collect::<Vec<_>>(),
            [
                "first_a",
                "first_b",
                "later",
                "original-first",
                "original-second"
            ]
        );
    }

    #[test]
    fn offset_to_position_converts_utf16_surrogate_pairs() {
        let text = "π\n😀target";
        assert_eq!(
            offset_to_position(text, TextSize::from("π\n😀".len() as u32)),
            json!({"line": 1, "character": 2})
        );
    }

    #[test]
    fn converts_ty_severity_and_diagnostic_code() {
        let source = python_source(3, "test.py", "x = 1");
        let warning = convert_diagnostic(
            &source,
            &json!({
                "severity": 2,
                "message": "invalid assignment",
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}
            }),
        );
        assert_eq!(warning.file, FileId(3));
        assert_eq!(warning.severity, Severity::Warning);
        assert_eq!(warning.code, "PYTY");
        assert_eq!(warning.origin, Origin::Project);
        assert_eq!(
            warning.range,
            TextRange::new(TextSize::from(0), TextSize::from(1))
        );

        let info = convert_diagnostic(&source, &json!({"severity": 3, "message": "info"}));
        assert_eq!(info.severity, Severity::Info);

        let hint = convert_diagnostic(&source, &json!({"severity": 4, "message": "hint"}));
        assert_eq!(hint.severity, Severity::Info);

        let defaults = convert_diagnostic(&source, &json!({}));
        assert_eq!(defaults.severity, Severity::Error);
        assert_eq!(defaults.message, "ty reported a Python diagnostic");
        assert_eq!(defaults.range, TextRange::empty(TextSize::from(0)));
    }

    #[test]
    fn read_messages_parses_framed_streams_and_reports_protocol_errors() {
        // Back-to-back messages with CRLF, LF, and mixed-case Content-Length headers.
        let m1 = r#"{"id":1,"result":true}"#;
        let m2 = r#"{"id":2,"result":"ok"}"#;
        let stream = format!(
            "{}{}",
            framed(m1, "\r\n", "Content-Length"),
            framed(m2, "\n", "content-length")
        );
        let (tx, rx) = mpsc::channel();
        read_messages(Cursor::new(stream.as_bytes()), tx);
        let items: Vec<Result<Value, String>> = rx.iter().collect();
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].as_ref().unwrap(),
            &json!({"id": 1, "result": true})
        );
        assert_eq!(
            items[1].as_ref().unwrap(),
            &json!({"id": 2, "result": "ok"})
        );

        // Clean EOF produces no messages or errors.
        let (tx, rx) = mpsc::channel();
        read_messages(Cursor::new(b""), tx);
        assert_eq!(rx.iter().count(), 0);

        // Missing Content-Length reports an error.
        let (tx, rx) = mpsc::channel();
        read_messages(Cursor::new(b"X-Other: 1\r\n\r\n{}"), tx);
        let err = rx.recv().unwrap().unwrap_err();
        assert!(err.contains("Content-Length"), "unexpected error: {err}");

        // Truncated body reports an IO error.
        let (tx, rx) = mpsc::channel();
        read_messages(Cursor::new(b"Content-Length: 50\r\n\r\n{\"a\":1}"), tx);
        assert!(rx.recv().unwrap().is_err());

        // Invalid JSON body reports a parse error.
        let (tx, rx) = mpsc::channel();
        read_messages(Cursor::new(b"Content-Length: 5\r\n\r\n{bad!"), tx);
        assert!(rx.recv().unwrap().is_err());
    }

    #[test]
    fn workspace_root_resolves_test_dir_parent_or_file_parent() {
        assert_eq!(workspace_root(&[]), None);

        let in_tests = [python_source(1, "/proj/tests/tb_top.py", "")];
        assert_eq!(workspace_root(&in_tests), Some(PathBuf::from("/proj")));

        let elsewhere = [python_source(2, "/proj/scripts/tb_top.py", "")];
        assert_eq!(
            workspace_root(&elsewhere),
            Some(PathBuf::from("/proj/scripts"))
        );
    }

    #[test]
    fn detects_missing_cocotb_import_diagnostics() {
        assert!(is_missing_cocotb_import(&json!({
            "code": "unresolved-import",
            "message": "Cannot resolve imported module `cocotb`"
        })));
        assert!(is_missing_cocotb_import(&json!({
            "code": "import-error",
            "message": "Missing COCOTB package"
        })));
        assert!(!is_missing_cocotb_import(&json!({
            "code": "unresolved-import",
            "message": "Cannot resolve imported module `alchitry`"
        })));
        assert!(!is_missing_cocotb_import(&json!({
            "code": "invalid-assignment",
            "message": "cocotb expected int"
        })));
    }

    #[test]
    fn ty_checker_empty_files_returns_empty_and_remains_cacheable() {
        let mut checker = TyChecker::new();
        assert!(checker.check(&[]).is_empty());
        assert!(checker.cache_results());
    }

    #[test]
    fn environment_ty_reports_syntax_and_type_errors_when_available() {
        let Some(mut checker) = TyChecker::from_environment() else {
            return;
        };
        let source = PythonSource {
            id: FileId(9),
            path: std::env::current_dir()
                .unwrap()
                .join("tests")
                .join("ty_checker_probe.py"),
            text: "import alchitry\nimport cocotb\n\ndef wrong() -> str:\n    return 1\n\ndef broken(:\n    pass\n".to_owned(),
            role: FileRole::Test,
        };
        let type_error_offset = source.text.find("return 1").unwrap();
        let syntax_error_offset = source.text.find("def broken").unwrap();
        let diagnostics = checker.check(&[source]);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| usize::from(diagnostic.range.start()) >= syntax_error_offset)
        );
        assert!(diagnostics.iter().any(|diagnostic| {
            let start = usize::from(diagnostic.range.start());
            start >= type_error_offset && start < syntax_error_offset
        }));
        assert!(!diagnostics.iter().any(|diagnostic| {
            let message = diagnostic.message.to_ascii_lowercase();
            message.contains("import")
                && message.contains("could not be resolved")
                && (message.contains("alchitry") || message.contains("cocotb"))
        }));
    }

    #[test]
    fn lazy_checker_retries_when_ty_is_unavailable() {
        if super::locate_ty().is_some() {
            return;
        }
        let mut checker = TyChecker::new();
        let source = PythonSource {
            id: FileId(10),
            path: std::env::current_dir()
                .unwrap()
                .join("tests")
                .join("ty_checker_missing_probe.py"),
            text: "value = 1\n".to_owned(),
            role: FileRole::Test,
        };
        assert!(checker.check(std::slice::from_ref(&source)).is_empty());
        assert!(!checker.cache_results());
        assert!(checker.check(&[source]).is_empty());
        assert!(!checker.cache_results());
    }

    #[test]
    fn environment_ty_provides_python_completions_when_available() {
        if std::env::var_os("ALCHITRY_TY").is_none() {
            return;
        }
        let Some(mut checker) = TyChecker::from_environment() else {
            return;
        };
        let text = "import alchitry\nalchitry.";
        let source = PythonSource {
            id: FileId(11),
            path: std::env::current_dir()
                .unwrap()
                .join("tests")
                .join("ty_checker_completion_probe.py"),
            text: text.to_owned(),
            role: FileRole::Test,
        };
        let completions =
            checker.completions(&[source], FileId(11), TextSize::from(text.len() as u32));
        assert!(
            completions
                .iter()
                .any(|completion| completion.label == "target")
        );
    }

    #[test]
    fn environment_ty_ranks_local_completions_and_omits_auto_imports() {
        if std::env::var_os("ALCHITRY_TY").is_none() {
            return;
        }
        let Some(mut checker) = TyChecker::from_environment() else {
            return;
        };
        let text = "counter_value = 1\nco";
        let source = PythonSource {
            id: FileId(12),
            path: std::env::current_dir()
                .unwrap()
                .join("tests")
                .join("ty_checker_ranking_probe.py"),
            text: text.to_owned(),
            role: FileRole::Test,
        };
        let completions = checker.completions(
            std::slice::from_ref(&source),
            FileId(12),
            TextSize::from(text.len() as u32),
        );
        assert!(completions.len() <= 100);
        assert!(
            completions
                .iter()
                .all(|completion| !completion.label.contains("(import"))
        );
        let local = completions
            .iter()
            .position(|completion| completion.label == "counter_value")
            .expect("local variable should be suggested");
        let builtin = completions
            .iter()
            .position(|completion| completion.label == "compile")
            .expect("compile builtin should be suggested");
        assert!(local < builtin);
    }

    #[test]
    fn builds_file_uri_for_absolute_and_relative_paths() {
        let cwd = std::env::current_dir().unwrap();
        let abs = cwd.join("test.py");
        let abs_uri = path_uri(&abs).expect("absolute path should produce URI");
        let rel_uri = path_uri(Path::new("test.py")).expect("relative path should produce URI");

        assert!(abs_uri.starts_with("file://"));
        assert!(abs_uri.ends_with("/test.py"));
        assert_eq!(rel_uri, abs_uri);
        assert_eq!(Url::parse(&abs_uri).unwrap().to_file_path().unwrap(), abs);
    }
}
