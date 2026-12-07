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

interface ProjectInfo {
    name?: string | null;
    board?: string | null;
    top?: string | null;
    files?: ProjectFile[];
    ipCores?: { name: string; files: number[] }[];
    candidates?: (ProjectCandidate | string)[];
}

class ProjectItem extends vscode.TreeItem {
    constructor(
        label: string,
        collapsibleState: vscode.TreeItemCollapsibleState,
        readonly children: ProjectItem[] = [],
        resourceUri?: vscode.Uri
    ) {
        super(label, collapsibleState);
        this.resourceUri = resourceUri;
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
        for (const core of info?.ipCores ?? []) {
            this.items.push(new ProjectItem(
                core.name,
                vscode.TreeItemCollapsibleState.Collapsed,
                core.files.map(id => new ProjectItem(`File ${id}`, vscode.TreeItemCollapsibleState.None))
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

export async function activate(context: vscode.ExtensionContext): Promise<void> {
    const configuration = vscode.workspace.getConfiguration('alchitry');
    const configuredPath = configuration.get<string>('serverPath', '').trim();
    const checkoutBinary = path.resolve(context.extensionPath, '../../target/debug/alchitry');
    const command = configuredPath || (fs.existsSync(checkoutBinary) ? checkoutBinary : 'alchitry');
    const workspaceFolder = vscode.workspace.workspaceFolders?.[0];
    const watcher = vscode.workspace.createFileSystemWatcher('**/*.{luc,sv,v,svh,vh,acf,xdc,pcf,sdc,alp}');
    const projectTree = new ProjectTreeProvider();
    const tree = vscode.window.createTreeView('alchitry.project', { treeDataProvider: projectTree });
    const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 100);
    status.command = 'alchitry.openProject';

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
            { scheme: 'alchitry-component', language: 'acf' }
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
            componentPaths: configuration.get<string[]>('componentPaths', [])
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
    context.subscriptions.push(
        watcher,
        tree,
        status,
        contentProvider,
        vscode.commands.registerCommand('alchitry.openProject', openProject),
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