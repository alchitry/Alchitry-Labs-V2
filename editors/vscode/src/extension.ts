import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import {
    LanguageClient,
    type LanguageClientOptions,
    type ServerOptions
} from 'vscode-languageclient/node';

let client: LanguageClient | undefined;

interface ProjectFile {
    id: number;
    path: string;
    uri: string;
    language: string;
    role: string;
}

interface ProjectCandidate {
    path: string;
    uri?: string;
}

interface ProjectPath {
    path: string;
    uri: string;
}

interface IpCore {
    name: string;
    vlnv?: string | null;
    part?: string | null;
    stub?: ProjectPath | null;
    xci?: ProjectPath | null;
    files?: ProjectPath[];
    simSources?: ProjectPath[];
}

interface ProjectInfo {
    name?: string | null;
    board?: string | null;
    top?: string | null;
    files?: ProjectFile[];
    ipCores?: IpCore[];
    candidates?: (ProjectCandidate | string)[];
}

class ProjectItem extends vscode.TreeItem {
    constructor(
        label: string,
        collapsibleState: vscode.TreeItemCollapsibleState,
        readonly children: ProjectItem[] = [],
        resourceUri?: vscode.Uri,
        description?: string
    ) {
        super(label, collapsibleState);
        this.resourceUri = resourceUri;
        this.description = description;
        if (resourceUri) {
            this.command = {
                command: 'vscode.open',
                title: 'Open Project File',
                arguments: [resourceUri]
            };
        }
    }
}

class ProjectTreeProvider implements vscode.TreeDataProvider<ProjectItem> {
    private readonly changed = new vscode.EventEmitter<ProjectItem | undefined>();
    readonly onDidChangeTreeData = this.changed.event;
    private items: ProjectItem[] = [];

    refresh(info: ProjectInfo | undefined): void {
        const files = info?.files ?? [];
        const groups = [
            ['Sources', files.filter(file => file.role === 'Source' && !file.language.includes('Constraint'))],
            ['Constraints', files.filter(file => file.language === 'Acf' || file.language.startsWith('NativeConstraint'))],
            ['Components', files.filter(file => file.role === 'Library')],
            ['External Interfaces', files.filter(file => file.role === 'Extern')]
        ] as const;
        this.items = groups
            .filter(([, entries]) => entries.length > 0)
            .map(([label, entries]) => new ProjectItem(
                label,
                vscode.TreeItemCollapsibleState.Collapsed,
                entries.map(file => new ProjectItem(
                    path.basename(file.path),
                    vscode.TreeItemCollapsibleState.None,
                    [],
                    vscode.Uri.parse(file.uri)
                ))
            ));
        const cores = info?.ipCores ?? [];
        if (cores.length > 0) {
            this.items.push(new ProjectItem(
                'IP Cores',
                vscode.TreeItemCollapsibleState.Collapsed,
                cores.map(core => {
                    const paths = new Map<string, { path: string; uri: string; kind: string }>();
                    if (core.stub) {
                        paths.set(core.stub.uri, { ...core.stub, kind: 'Stub' });
                    }
                    if (core.xci) {
                        paths.set(core.xci.uri, { ...core.xci, kind: 'XCI' });
                    }
                    for (const file of core.files ?? []) {
                        const kind = file.path.toLowerCase().endsWith('.veo') ? 'Instantiation template' : 'IP file';
                        if (!paths.has(file.uri)) {
                            paths.set(file.uri, { ...file, kind });
                        }
                    }
                    for (const file of core.simSources ?? []) {
                        paths.set(file.uri, { ...file, kind: 'Simulation source' });
                    }
                    const children = [...paths.values()].map(file => new ProjectItem(
                        path.basename(file.path),
                        vscode.TreeItemCollapsibleState.None,
                        [],
                        file.uri ? vscode.Uri.parse(file.uri) : undefined,
                        file.kind
                    ));
                    const item = new ProjectItem(
                        core.name,
                        vscode.TreeItemCollapsibleState.Collapsed,
                        children
                    );
                    item.description = core.vlnv ?? core.part ?? undefined;
                    return item;
                })
            ));
        }
        if (this.items.length === 0) {
            const candidates = (info?.candidates ?? []).map(candidate =>
                typeof candidate === 'string' ? candidate : candidate.path
            );
            if (candidates.length > 0) {
                this.items.push(new ProjectItem(
                    'Available Projects',
                    vscode.TreeItemCollapsibleState.Collapsed,
                    candidates.map(candidate => new ProjectItem(path.basename(candidate), vscode.TreeItemCollapsibleState.None))
                ));
            }
        }
        this.changed.fire(undefined);
    }

    getTreeItem(element: ProjectItem): vscode.TreeItem {
        return element;
    }

    getChildren(element?: ProjectItem): vscode.ProviderResult<ProjectItem[]> {
        return element ? element.children : this.items;
    }
}

class ComponentContentProvider implements vscode.TextDocumentContentProvider {
    constructor(private readonly languageClient: LanguageClient) {}

    async provideTextDocumentContent(uri: vscode.Uri): Promise<string> {
        const source = await this.languageClient.sendRequest<{ text: string }>(
            'alchitry/componentSource',
            { uri: uri.toString() }
        );
        return source.text;
    }
}

function isExistingFile(candidate: string): boolean {
    try {
        return fs.statSync(candidate).isFile();
    } catch {
        return false;
    }
}

export function resolveServerCommand(
    extensionPath: string,
    configuredPath: string,
    platform: NodeJS.Platform = process.platform
): string {
    const trimmed = configuredPath.trim();
    if (trimmed) {
        return trimmed;
    }
    const binaryName = platform === 'win32' ? 'alchitry.exe' : 'alchitry';
    const bundledBinary = path.join(extensionPath, 'bin', binaryName);
    if (isExistingFile(bundledBinary)) {
        return bundledBinary;
    }
    const checkoutBinary = path.resolve(extensionPath, '../../target/debug', binaryName);
    if (isExistingFile(checkoutBinary)) {
        return checkoutBinary;
    }
    return 'alchitry';
}

export async function activate(context: vscode.ExtensionContext): Promise<void> {
    const configuration = vscode.workspace.getConfiguration('alchitry');
    const configuredPath = configuration.get<string>('serverPath', '');
    const command = resolveServerCommand(context.extensionPath, configuredPath);
    const workspaceFolder = vscode.workspace.workspaceFolders?.[0];
    const watcher = vscode.workspace.createFileSystemWatcher('**/*.{luc,sv,v,svh,vh,acf,xdc,pcf,sdc,alp}');
    const projectTree = new ProjectTreeProvider();
    const tree = vscode.window.createTreeView('alchitry.project', { treeDataProvider: projectTree });
    const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 100);
    const buildStatus = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 99);
    const buildOutput = vscode.window.createOutputChannel('Alchitry Build');
    status.command = 'alchitry.openProject';
    buildStatus.command = 'alchitry.build';
    buildStatus.text = '$(tools) Build';
    buildStatus.tooltip = 'Build the current Alchitry project';
    buildStatus.show();

    const updateProject = async (info?: ProjectInfo): Promise<void> => {
        let projectInfo = info;
        if (!projectInfo && client) {
            try {
                projectInfo = await client.sendRequest<ProjectInfo>('alchitry/projectInfo');
            } catch {
                projectInfo = undefined;
            }
        }
        projectTree.refresh(projectInfo);
        status.text = projectInfo?.name
            ? `$(device-desktop) ${projectInfo.name}${projectInfo.board ? ` · ${projectInfo.board}` : ''}`
            : '$(device-desktop) Select Alchitry Project';
        status.tooltip = projectInfo?.top ? `Top module: ${projectInfo.top}` : 'Open an Alchitry project';
        status.show();
    };

    const openProject = async (): Promise<void> => {
        let info: ProjectInfo | undefined;
        try {
            info = client ? await client.sendRequest<ProjectInfo>('alchitry/projectInfo') : undefined;
        } catch {
            info = undefined;
        }
        const candidates = (info?.candidates ?? []).map(candidate =>
            typeof candidate === 'string' ? { path: candidate } : candidate
        );
        let projectPath: string | undefined;
        if (candidates.length > 0) {
            const picked = await vscode.window.showQuickPick(
                candidates.map(candidate => ({
                    label: path.basename(candidate.path),
                    description: candidate.path,
                    path: candidate.path
                })),
                { placeHolder: 'Choose an Alchitry project' }
            );
            projectPath = picked?.path;
        } else {
            const picked = await vscode.window.showOpenDialog({
                canSelectMany: false,
                filters: { 'Alchitry Project': ['alp'] },
                openLabel: 'Open Project'
            });
            projectPath = picked?.[0]?.fsPath;
        }
        if (!projectPath) {
            return;
        }
        const workspaceFolder = vscode.workspace.workspaceFolders?.[0];
        if (!workspaceFolder || !projectPath.startsWith(`${workspaceFolder.uri.fsPath}${path.sep}`)) {
            await vscode.commands.executeCommand('vscode.openFolder', vscode.Uri.file(path.dirname(projectPath)), true);
            return;
        }
        const relative = path.relative(workspaceFolder.uri.fsPath, projectPath);
        await vscode.workspace.getConfiguration('alchitry').update(
            'project',
            relative,
            vscode.ConfigurationTarget.Workspace
        );
    };

    const build = async (): Promise<void> => {
        if (!client) {
            return;
        }
        buildOutput.clear();
        buildOutput.show(true);
        buildStatus.text = '$(sync~spin) Building';
        try {
            await client.sendRequest<{ started: boolean }>('alchitry/build');
        } catch (error) {
            buildStatus.text = '$(error) Build failed';
            buildOutput.appendLine(String(error));
            void vscode.window.showErrorMessage(`Alchitry build could not start: ${String(error)}`);
        }
    };

    const cancelBuild = async (): Promise<void> => {
        if (client) {
            await client.sendNotification('alchitry/cancelBuild');
        }
    };

    const serverOptions: ServerOptions = {
        command,
        args: ['lsp'],
        options: workspaceFolder ? { cwd: workspaceFolder.uri.fsPath } : {}
    };
    const clientOptions: LanguageClientOptions = {
        documentSelector: [
            { scheme: 'file', language: 'lucid' },
            { scheme: 'file', language: 'verilog' },
            { scheme: 'file', language: 'systemverilog' },
            { scheme: 'file', language: 'acf' },
            { scheme: 'file', language: 'xdc' },
            { scheme: 'file', language: 'pcf' },
            { scheme: 'file', language: 'sdc' },
            { scheme: 'file', language: 'alchitry-project' },
            { scheme: 'alchitry-component', language: 'lucid' },
            { scheme: 'alchitry-component', language: 'verilog' },
            { scheme: 'alchitry-component', language: 'systemverilog' },
            { scheme: 'alchitry-component', language: 'acf' },
            { scheme: 'alchitry-component', language: 'xdc' },
            { scheme: 'alchitry-component', language: 'pcf' },
            { scheme: 'alchitry-component', language: 'sdc' }
        ],
        synchronize: {
            configurationSection: 'alchitry',
            fileEvents: watcher
        },
        initializationOptions: {
            top: configuration.get<string>('top', '') || null,
            lint: configuration.get<boolean>('lint', true),
            externs: configuration.get<string[]>('externs', []),
            project: configuration.get<string>('project', '') || null,
            board: configuration.get<string>('board', '') || null,
            componentPaths: configuration.get<string[]>('componentPaths', []),
            vivadoPath: configuration.get<string>('vivadoPath', '') || null,
            iceCubePath: configuration.get<string>('iceCubePath', '') || null,
            iceCubeLicense: configuration.get<string>('iceCubeLicense', '') || null,
            jobs: configuration.get<number>('jobs', 1)
        }
    };

    client = new LanguageClient('alchitry', 'Alchitry HDL', serverOptions, clientOptions);
    const contentProvider = vscode.workspace.registerTextDocumentContentProvider(
        'alchitry-component',
        new ComponentContentProvider(client)
    );
    client.onNotification('alchitry/projectChanged', (info: ProjectInfo) => {
        void updateProject(info);
    });
    client.onNotification('alchitry/buildOutput', (message: { text: string }) => {
        buildOutput.appendLine(message.text);
    });
    client.onNotification('alchitry/buildFinished', (result: {
        success: boolean;
        error?: string;
        directory?: string;
        bitstream?: string;
        timing?: {
            status?: 'met' | 'met_with_warning' | 'failed' | 'unknown';
            constraintsMet: boolean;
            toolchain?: string;
            reportStage?: string;
            marginalWarning?: string;
            wnsNs?: number;
            tnsNs?: number;
            whsNs?: number;
            fmaxMhz?: number;
            failingEndpoints?: number;
            checkpointPath?: string;
            paths?: Array<{
                index: number;
                checkType: string;
                slackNs?: number;
                source: string;
                destination: string;
                logicLevels?: number;
                routePercent?: number;
                diagnoses?: string[];
            }>;
        };
    }) => {
        if (result.success) {
            const t = result.timing;
            const timingFailed = Boolean(
                t && (t.status === 'failed' || (!t.constraintsMet && t.status !== 'unknown'))
            );
            if (timingFailed && t) {
                const wns = t.wnsNs !== undefined ? ` (WNS ${t.wnsNs.toFixed(2)} ns)` : '';
                buildStatus.text = `$(warning) Timing failed${wns}`;
            } else if (t && t.status === 'met_with_warning') {
                const fmax = t.fmaxMhz !== undefined ? ` (${t.fmaxMhz.toFixed(1)} MHz)` : '';
                buildStatus.text = `$(warning) Build marginal${fmax}`;
            } else if (t?.fmaxMhz !== undefined) {
                buildStatus.text = `$(check) Build complete (${t.fmaxMhz.toFixed(1)} MHz)`;
            } else {
                buildStatus.text = '$(check) Build complete';
            }

            buildOutput.appendLine(`Build completed: ${result.directory ?? ''}`);
            if (result.bitstream) {
                buildOutput.appendLine(`Bitstream: ${result.bitstream}`);
            }
            if (t) {
                const stage = t.toolchain && t.reportStage ? ` (${t.toolchain} · ${t.reportStage})` : '';
                buildOutput.appendLine(`Timing constraints met: ${t.constraintsMet}${stage}`);
                if (t.marginalWarning) {
                    buildOutput.appendLine(`WARNING: ${t.marginalWarning}`);
                    void vscode.window.showWarningMessage(t.marginalWarning);
                }
                if (t.wnsNs !== undefined) {
                    const tns = t.tnsNs !== undefined ? ` · TNS ${t.tnsNs.toFixed(3)} ns` : '';
                    buildOutput.appendLine(`  Setup WNS: ${t.wnsNs.toFixed(3)} ns${tns}`);
                }
                if (t.whsNs !== undefined) {
                    buildOutput.appendLine(`  Hold WHS: ${t.whsNs.toFixed(3)} ns`);
                }
                if (t.fmaxMhz !== undefined) {
                    buildOutput.appendLine(`  Est. Fmax: ${t.fmaxMhz.toFixed(1)} MHz`);
                }
                if (t.failingEndpoints && t.failingEndpoints > 0) {
                    buildOutput.appendLine(`  Failing endpoints: ${t.failingEndpoints}`);
                }
                if (t.checkpointPath) {
                    buildOutput.appendLine(`  Vivado checkpoint: ${t.checkpointPath}`);
                }
                if (timingFailed) {
                    const wnsStr = t.wnsNs !== undefined ? ` (WNS ${t.wnsNs.toFixed(3)} ns)` : '';
                    void vscode.window.showWarningMessage(
                        `Alchitry build failed timing${wnsStr}. See Alchitry Build output for critical paths.`
                    );
                }
                if (t.paths && t.paths.length > 0) {
                    buildOutput.appendLine('Top timing paths:');
                    for (const p of t.paths.slice(0, 5)) {
                        const slack = p.slackNs !== undefined ? `${p.slackNs >= 0 ? '+' : ''}${p.slackNs.toFixed(3)} ns` : '—';
                        const diag = p.diagnoses && p.diagnoses.length > 0 ? ` [${p.diagnoses.join('; ')}]` : '';
                        buildOutput.appendLine(`  #${p.index} [${p.checkType}] ${slack}: ${p.source} -> ${p.destination}${diag}`);
                    }
                }
            }
        } else {
            buildStatus.text = '$(error) Build failed';
            buildOutput.appendLine(result.error ?? 'Build failed');
            void vscode.window.showErrorMessage(`Alchitry build failed: ${result.error ?? 'unknown error'}`);
        }
    });
    context.subscriptions.push(
        watcher,
        tree,
        status,
        buildStatus,
        buildOutput,
        contentProvider,
        vscode.commands.registerCommand('alchitry.openProject', openProject),
        vscode.commands.registerCommand('alchitry.build', build),
        vscode.commands.registerCommand('alchitry.cancelBuild', cancelBuild),
        client
    );
    await client.start();
    await updateProject();
}

export async function deactivate(): Promise<void> {
    if (client) {
        await client.stop();
        client = undefined;
    }
}