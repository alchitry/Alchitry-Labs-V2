import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import {
    LanguageClient,
    type LanguageClientOptions,
    type ServerOptions
} from 'vscode-languageclient/node';

let client: LanguageClient | undefined;

export async function activate(context: vscode.ExtensionContext): Promise<void> {
    const configuration = vscode.workspace.getConfiguration('alchitry');
    const configuredPath = configuration.get<string>('serverPath', '').trim();
    const checkoutBinary = path.resolve(context.extensionPath, '../../target/debug/alchitry');
    const command = configuredPath || (fs.existsSync(checkoutBinary) ? checkoutBinary : 'alchitry');
    const workspaceFolder = vscode.workspace.workspaceFolders?.[0];
    const watcher = vscode.workspace.createFileSystemWatcher('**/*.{luc,sv,v,svh,vh}');

    const serverOptions: ServerOptions = {
        command,
        args: ['lsp'],
        options: workspaceFolder ? { cwd: workspaceFolder.uri.fsPath } : {}
    };
    const clientOptions: LanguageClientOptions = {
        documentSelector: [
            { scheme: 'file', language: 'lucid' },
            { scheme: 'file', language: 'verilog' },
            { scheme: 'file', language: 'systemverilog' }
        ],
        synchronize: {
            configurationSection: 'alchitry',
            fileEvents: watcher
        },
        initializationOptions: {
            top: configuration.get<string>('top', '') || null,
            lint: configuration.get<boolean>('lint', true),
            externs: configuration.get<string[]>('externs', [])
        }
    };

    client = new LanguageClient('alchitry', 'Alchitry HDL', serverOptions, clientOptions);
    context.subscriptions.push(watcher, client);
    await client.start();
}

export async function deactivate(): Promise<void> {
    if (client) {
        await client.stop();
        client = undefined;
    }
}