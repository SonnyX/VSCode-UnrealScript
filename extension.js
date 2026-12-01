// UnrealScript extension: starts the uc-lsp language server and registers the uc-mcp server.
const path = require('path');
const fs = require('fs');
const vscode = require('vscode');
const { LanguageClient } = require('vscode-languageclient/node');

let client;

// The one package carries a build for every platform in server/<platform>-<arch>/
// (win32-x64, linux-arm64, darwin-arm64, ...); pick this machine's. Arm64 Windows and macOS can
// also run the x64 build (emulation), and a local build may sit directly in server/.
function bundledExe(context, name) {
  const exe = process.platform === 'win32' ? `${name}.exe` : name;
  const dirs = [`${process.platform}-${process.arch}`];
  if (process.arch === 'arm64' && (process.platform === 'win32' || process.platform === 'darwin')) {
    dirs.push(`${process.platform}-x64`);
  }
  dirs.push('');
  for (const dir of dirs) {
    const bundled = context.asAbsolutePath(path.join('server', dir, exe));
    if (!fs.existsSync(bundled)) continue;
    // a vsix does not keep the executable bit on Linux and macOS: set it before use
    if (process.platform !== 'win32') {
      try {
        fs.chmodSync(bundled, 0o755);
      } catch (_) {
        // read-only install folder: use it as it is
      }
    }
    return bundled;
  }
  return undefined;
}

function serverPath(context) {
  const cfg = vscode.workspace.getConfiguration('unrealscript');
  const configured = cfg.get('server.path');
  if (configured) return configured;
  return bundledExe(context, 'uc-lsp') || 'uc-lsp'; // else PATH
}

function mcpPath(context) {
  const configured = vscode.workspace.getConfiguration('unrealscript').get('mcp.path');
  if (configured) return configured;
  return bundledExe(context, 'uc-mcp') || 'uc-mcp'; // else PATH
}

// the trees the MCP server indexes: unrealscript.sourceRoots, else each workspace folder's
// Src (or Development/Src), else the folder itself
function mcpRoots() {
  const roots = vscode.workspace.getConfiguration('unrealscript').get('sourceRoots') || [];
  if (roots.length) return roots;
  return (vscode.workspace.workspaceFolders || []).map((f) => {
    const p = f.uri.fsPath;
    for (const sub of [['Src'], ['Development', 'Src']]) {
      const c = path.join(p, ...sub);
      if (fs.existsSync(c)) return c;
    }
    return p;
  });
}

// tells VS Code (chat / agent mode) that this extension brings an MCP server
function registerMcp(context) {
  if (!vscode.lm || !vscode.lm.registerMcpServerDefinitionProvider || !vscode.McpStdioServerDefinition) return;
  const changed = new vscode.EventEmitter();
  context.subscriptions.push(
    changed,
    vscode.lm.registerMcpServerDefinitionProvider('unrealscript.mcp', {
      onDidChangeMcpServerDefinitions: changed.event,
      provideMcpServerDefinitions: async () => {
        if (!vscode.workspace.getConfiguration('unrealscript').get('mcp.enabled', true)) return [];
        const roots = mcpRoots();
        if (!roots.length) return [];
        const args = roots.flatMap((r) => ['--src', r]);
        const conventions = vscode.workspace.getConfiguration('unrealscript').get('mcp.conventions');
        if (conventions) args.push('--conventions', conventions);
        const version = context.extension && context.extension.packageJSON ? context.extension.packageJSON.version : undefined;
        return [new vscode.McpStdioServerDefinition('UnrealScript', mcpPath(context), args, {}, version)];
      },
    }),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration('unrealscript.sourceRoots') || e.affectsConfiguration('unrealscript.mcp')) changed.fire();
    }),
    vscode.workspace.onDidChangeWorkspaceFolders(() => changed.fire())
  );
}

async function start(context) {
  const cfg = vscode.workspace.getConfiguration('unrealscript');
  const command = serverPath(context);
  const serverOptions = { run: { command }, debug: { command } };
  const clientOptions = {
    documentSelector: [{ scheme: 'file', language: 'unrealscript' }],
    synchronize: {
      fileEvents: vscode.workspace.createFileSystemWatcher('**/*.{uc,uci}'),
      // rule settings changes are sent to the server as they happen
      configurationSection: 'unrealscript',
    },
    initializationOptions: {
      sourceRoots: cfg.get('sourceRoots'),
      workspaceDiagnostics: cfg.get('workspaceDiagnostics'),
      diagnosticRules: cfg.get('diagnostics.rules'),
      lintStockPackages: cfg.get('diagnostics.lintStockPackages'),
      defines: cfg.get('defines'),
    },
  };
  client = new LanguageClient('unrealscript', 'UnrealScript', serverOptions, clientOptions);
  clientReady = client.start();
  await clientReady;
}

// code lens targets: (uri, position, locations) as plain JSON from the server
async function showLocations(uri, position, locations) {
  const c = client.protocol2CodeConverter;
  await vscode.commands.executeCommand(
    'editor.action.showReferences',
    c.asUri(uri),
    c.asPosition(position),
    (locations || []).map((l) => c.asLocation(l))
  );
}

// Override function...: pick an inherited function, insert a stub with a Super call
async function overrideFunction(uri, position) {
  const editor = vscode.window.activeTextEditor;
  if (!client) return;
  if (!uri && editor) {
    uri = editor.document.uri.toString();
    position = { line: editor.selection.active.line, character: editor.selection.active.character };
  }
  if (!uri) return;
  const textDocument = { uri };
  const items = await client.sendRequest('unrealscript/overridable', { textDocument, position });
  if (!items || items.length === 0) {
    vscode.window.showInformationMessage('UnrealScript: nothing to override here');
    return;
  }
  const pick = await vscode.window.showQuickPick(
    items.map((i) => ({ label: (i.event ? '$(symbol-event) ' : '$(symbol-method) ') + i.label, description: i.description, detail: i.detail, item: i })),
    { placeHolder: 'Function to override', matchOnDescription: true, matchOnDetail: true }
  );
  if (!pick) return;
  const edit = await client.sendRequest('unrealscript/override', { textDocument, position, f: pick.item.f, i: pick.item.i });
  if (edit) await vscode.workspace.applyEdit(await client.protocol2CodeConverter.asWorkspaceEdit(edit));
}

// per-class replication overview, opened as a markdown preview
async function showReplication() {
  const editor = vscode.window.activeTextEditor;
  if (!client || !editor) return;
  let r;
  try {
    r = await client.sendRequest('unrealscript/replication', { uri: editor.document.uri.toString() });
  } catch (e) {
    vscode.window.showInformationMessage(`UnrealScript: ${e.message || e}`);
    return;
  }
  const doc = await vscode.workspace.openTextDocument({ language: 'markdown', content: r.markdown });
  await vscode.commands.executeCommand('markdown.showPreview', doc.uri);
}

// every server function a client can call, with unchecked parameters and taint findings
async function showAttackSurface() {
  if (!client) return;
  let r;
  try {
    r = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Window, title: 'UnrealScript: attack surface' },
      () => client.sendRequest('unrealscript/attackSurface', {})
    );
  } catch (e) {
    vscode.window.showInformationMessage(`UnrealScript: ${e.message || e}`);
    return;
  }
  const doc = await vscode.workspace.openTextDocument({ language: 'markdown', content: r.markdown });
  await vscode.commands.executeCommand('markdown.showPreview', doc.uri);
}

// Crash report: a UDK minidump (unreal-v*.dmp) and/or Launch log, read by the language server.
// Drop a .dmp into VS Code (custom editor), use the button on an open .log, the explorer
// context menu, or the command to pick files.
async function crashReport(uri, uris) {
  let files = (uris && uris.length ? uris : uri ? [uri] : []).map((u) => u.fsPath);
  if (!files.length) {
    const picked = await vscode.window.showOpenDialog({
      canSelectMany: true,
      openLabel: 'Analyze crash',
      filters: { 'Crash dump or log': ['dmp', 'log'], 'All files': ['*'] },
    });
    if (!picked) return;
    files = picked.map((u) => u.fsPath);
  }
  if (!client) {
    vscode.window.showErrorMessage('UnrealScript: the language server is not running');
    return;
  }
  await clientReady;
  let r;
  try {
    r = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Notification, title: 'Reading crash files...' },
      () => client.sendRequest('unrealscript/crashReport', { paths: files })
    );
  } catch (e) {
    vscode.window.showErrorMessage(`UnrealScript: ${e.message || e}`);
    return;
  }
  const doc = await vscode.workspace.openTextDocument({ language: 'markdown', content: r.markdown });
  await vscode.commands.executeCommand('markdown.showPreview', doc.uri);
}

let clientReady = Promise.resolve();

class CrashDumpEditor {
  openCustomDocument(uri) {
    return { uri, dispose() {} };
  }
  async resolveCustomEditor(document, panel) {
    panel.webview.html = '<p>Opening the crash report...</p>';
    await crashReport(document.uri);
    panel.dispose();
  }
}

// UCC build tasks: `UDK.com make` with compiler errors in the Problems panel
function findUdk() {
  const cfg = vscode.workspace.getConfiguration('unrealscript');
  const configured = cfg.get('build.command');
  if (configured) return configured;
  for (const f of vscode.workspace.workspaceFolders || []) {
    let dir = f.uri.fsPath;
    for (let i = 0; i < 5; i++) {
      for (const bin of ['Binaries/Win64/UDK.com', 'Binaries/Win32/UDK.com', 'Binaries/Win64/UDK.exe']) {
        const p = path.join(dir, bin);
        if (fs.existsSync(p)) return `"${p}"`;
      }
      const up = path.dirname(dir);
      if (up === dir) break;
      dir = up;
    }
  }
  return 'UDK.com';
}

function buildTask(name, args) {
  const def = { type: 'unrealscript', args };
  const exec = new vscode.ShellExecution(`${findUdk()} ${args.join(' ')}`);
  const task = new vscode.Task(def, vscode.TaskScope.Workspace, name, 'UnrealScript', exec, ['$ucc']);
  task.group = vscode.TaskGroup.Build;
  return task;
}

async function activate(context) {
  context.subscriptions.push(
    vscode.tasks.registerTaskProvider('unrealscript', {
      provideTasks: () => [buildTask('make', ['make', '-unattended']), buildTask('make -full', ['make', '-full', '-unattended'])],
      resolveTask: (task) => (task.definition.args ? buildTask(task.name, task.definition.args) : undefined),
    })
  );
  context.subscriptions.push(
    vscode.commands.registerCommand('unrealscript.restartServer', async () => {
      if (client) await client.stop();
      await start(context);
    }),
    vscode.commands.registerCommand('unrealscript.showLocations', showLocations),
    vscode.commands.registerCommand('unrealscript.overrideFunction', overrideFunction),
    vscode.commands.registerCommand('unrealscript.showReplication', showReplication),
    vscode.commands.registerCommand('unrealscript.showAttackSurface', showAttackSurface),
    vscode.commands.registerCommand('unrealscript.crashReport', crashReport),
    vscode.window.registerCustomEditorProvider('unrealscript.crashDump', new CrashDumpEditor())
  );
  registerMcp(context);
  try {
    await start(context);
  } catch (e) {
    vscode.window.showErrorMessage(`UnrealScript: could not start the language server (${serverPath(context)}): ${e}`);
  }
}

function deactivate() {
  return client ? client.stop() : undefined;
}

module.exports = { activate, deactivate };
