import * as vscode from 'vscode';
import { spawn, ChildProcess } from 'child_process';
import * as readline from 'readline';
import * as path from 'path';
import * as fs from 'fs';
import { isSupportedLanguage, renderPanelHtml } from './util';
import { downloadAndVerifyBinary } from './download';

interface PendingRequest {
    resolve: (result: unknown) => void;
    reject: (err: Error) => void;
    timer: NodeJS.Timeout;
}

const MCP_PROTOCOL_VERSION = '2025-11-25';
const MCP_REQUEST_TIMEOUT_MS = 30_000;

let mcpProcess: ChildProcess | null = null;
let requestId = 1;
const pendingRequests = new Map<number, PendingRequest>();
let outputChannel: vscode.OutputChannel | null = null;

function rejectAllPending(reason: string) {
    const err = new Error(reason);
    for (const [id, entry] of pendingRequests.entries()) {
        clearTimeout(entry.timer);
        pendingRequests.delete(id);
        entry.reject(err);
    }
}

export async function activate(context: vscode.ExtensionContext) {
    outputChannel = vscode.window.createOutputChannel('CHRONOS Agent');
    context.subscriptions.push(outputChannel);

    const extVersion: string =
        typeof context.extension?.packageJSON?.version === 'string'
            ? context.extension.packageJSON.version
            : '1.8.2';

    const config = vscode.workspace.getConfiguration('chronos');
    let binaryPath = config.get<string>('mcpBinaryPath');

    if (!binaryPath || binaryPath.trim() === '') {
        const ext = process.platform === 'win32' ? '.exe' : '';
        const bundledPath = path.join(context.globalStorageUri.fsPath, `chronos-mcp${ext}`);

        if (fs.existsSync(bundledPath)) {
            binaryPath = bundledPath;
        } else {
            const action = await vscode.window.showWarningMessage(
                'CHRONOS Agent MCP binary not found. Do you want to download the pre-compiled binary?',
                'Download',
                'Configure Path'
            );

            if (action === 'Download') {
                binaryPath = await downloadBinary(context, extVersion);
                if (!binaryPath) {
                    return;
                }
            } else if (action === 'Configure Path') {
                await vscode.commands.executeCommand('workbench.action.openSettings', 'chronos.mcpBinaryPath');
                return;
            } else {
                return;
            }
        }
    }

    await startMcpServer(binaryPath, extVersion);

    context.subscriptions.push(
        vscode.workspace.onDidSaveTextDocument(async (doc) => {
            if (isSupportedLanguage(doc.languageId)) {
                await analyzeFile(doc.fileName);
            }
        }),
        vscode.commands.registerCommand('chronos.analyze', async () => {
            const editor = vscode.window.activeTextEditor;
            if (editor) {
                await analyzeFile(editor.document.fileName);
            }
        }),
        vscode.commands.registerCommand('chronos.showHotspots', showHotspots),
        vscode.commands.registerCommand('chronos.blastRadius', async () => {
            const symbol = await vscode.window.showInputBox({ prompt: 'Symbol name?' });
            if (symbol) {
                await showBlastRadius(symbol);
            }
        })
    );
}

async function startMcpServer(binaryPath: string, extVersion: string): Promise<void> {
    const workspace = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath || '.';
    outputChannel?.appendLine(`Starting MCP Server from: ${binaryPath}`);

    try {
        mcpProcess = spawn(binaryPath, ['--workspace', workspace]);

        const rl = readline.createInterface({ input: mcpProcess.stdout! });
        rl.on('line', (line) => {
            let msg: { id?: number; result?: unknown; error?: { code?: number; message?: string } };
            try {
                msg = JSON.parse(line);
            } catch {
                return;
            }
            if (typeof msg.id === 'number' && pendingRequests.has(msg.id)) {
                const entry = pendingRequests.get(msg.id)!;
                clearTimeout(entry.timer);
                pendingRequests.delete(msg.id);
                if (msg.error) {
                    const errMsg = msg.error.message || JSON.stringify(msg.error);
                    entry.reject(new Error(`MCP error (${msg.error.code ?? 'unknown'}): ${errMsg}`));
                } else {
                    entry.resolve(msg.result);
                }
            }
        });

        mcpProcess.stderr?.on('data', (data: Buffer) => {
            outputChannel?.appendLine(`[MCP STDERR] ${data.toString()}`);
        });

        mcpProcess.on('error', (err) => {
            outputChannel?.appendLine(`MCP Server process error: ${err.message}`);
            mcpProcess = null;
            rejectAllPending(`MCP server failed: ${err.message}`);
        });

        mcpProcess.on('exit', (code, signal) => {
            outputChannel?.appendLine(`MCP Server exited (code=${code}, signal=${signal})`);
            mcpProcess = null;
            rejectAllPending(`MCP server exited unexpectedly (code=${code}, signal=${signal})`);
        });

        await sendMcpRequest('initialize', {
            protocolVersion: MCP_PROTOCOL_VERSION,
            capabilities: {},
            clientInfo: {
                name: 'chronos-vscode',
                version: extVersion,
            },
        });
        sendMcpNotification('notifications/initialized', {});
        outputChannel?.appendLine('MCP Server initialized successfully.');
    } catch (e) {
        const message = e instanceof Error ? e.message : String(e);
        outputChannel?.appendLine(`Failed to initialize MCP server: ${message}`);
        vscode.window.showErrorMessage(`Failed to start CHRONOS MCP server: ${message}`);
    }
}

function sendMcpNotification(method: string, params: Record<string, unknown>): void {
    if (!mcpProcess || !mcpProcess.stdin || mcpProcess.stdin.destroyed) {
        return;
    }
    const payload = JSON.stringify({ jsonrpc: '2.0', method, params }) + '\n';
    mcpProcess.stdin.write(payload);
}

function sendMcpRequest(method: string, params: Record<string, unknown>): Promise<any> {
    return new Promise((resolve, reject) => {
        if (!mcpProcess || !mcpProcess.stdin || mcpProcess.stdin.destroyed) {
            reject(new Error(`MCP server is not running (cannot invoke '${method}')`));
            return;
        }
        const id = requestId++;
        const timer = setTimeout(() => {
            pendingRequests.delete(id);
            reject(new Error(`MCP request '${method}' timed out after ${MCP_REQUEST_TIMEOUT_MS / 1000}s`));
        }, MCP_REQUEST_TIMEOUT_MS);

        pendingRequests.set(id, { resolve, reject, timer });
        const msg = JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n';
        mcpProcess.stdin.write(msg, (err) => {
            if (err && pendingRequests.has(id)) {
                clearTimeout(timer);
                pendingRequests.delete(id);
                reject(err);
            }
        });
    });
}

async function analyzeFile(filePath: string) {
    if (!mcpProcess) {
        return;
    }
    await vscode.window.withProgress(
        {
            location: vscode.ProgressLocation.Window,
            title: 'CHRONOS: Analyzing...',
        },
        async () => {
            try {
                await sendMcpRequest('tools/call', {
                    name: 'chronos_analyze_file',
                    arguments: { file_path: filePath },
                });
                vscode.window.setStatusBarMessage('$(check) CHRONOS: Analyzed', 3000);
            } catch (e) {
                const message = e instanceof Error ? e.message : String(e);
                outputChannel?.appendLine(`Analyze failed for ${filePath}: ${message}`);
                vscode.window.showErrorMessage(`CHRONOS analyze failed: ${message}`);
            }
        }
    );
}

async function showHotspots() {
    if (!mcpProcess) {
        return;
    }
    try {
        const result = await sendMcpRequest('tools/call', {
            name: 'chronos_query_hotspots',
            arguments: { top_n: 10 },
        });
        const bodyText = typeof result?.content?.[0]?.text === 'string' ? result.content[0].text : 'No data';
        const panel = vscode.window.createWebviewPanel(
            'chronosHotspots',
            'CHRONOS: Hotspots',
            vscode.ViewColumn.Beside,
            { enableScripts: false }
        );
        panel.webview.html = renderPanelHtml('CHRONOS: Hotspots', bodyText);
    } catch (e) {
        const message = e instanceof Error ? e.message : String(e);
        vscode.window.showErrorMessage(`CHRONOS hotspots failed: ${message}`);
    }
}

async function showBlastRadius(symbol: string) {
    if (!mcpProcess) {
        return;
    }
    try {
        const result = await sendMcpRequest('tools/call', {
            name: 'chronos_blast_radius',
            arguments: { symbol_name: symbol },
        });
        const bodyText = typeof result?.content?.[0]?.text === 'string' ? result.content[0].text : 'Analysis failed';
        const panel = vscode.window.createWebviewPanel(
            'chronosBlastRadius',
            `CHRONOS: ${symbol}`,
            vscode.ViewColumn.Beside,
            { enableScripts: false }
        );
        panel.webview.html = renderPanelHtml(`Blast Radius: ${symbol}`, bodyText);
    } catch (e) {
        const message = e instanceof Error ? e.message : String(e);
        vscode.window.showErrorMessage(`CHRONOS blast radius failed: ${message}`);
    }
}

async function downloadBinary(context: vscode.ExtensionContext, extVersion: string): Promise<string | undefined> {
    const destDir = context.globalStorageUri.fsPath;
    return await vscode.window.withProgress(
        {
            location: vscode.ProgressLocation.Notification,
            title: `Downloading CHRONOS MCP v${extVersion}...`,
            cancellable: false,
        },
        async (progress) => {
            try {
                const binaryPath = await downloadAndVerifyBinary({
                    version: extVersion,
                    destDir,
                    onProgress: (message) => progress.report({ message }),
                });
                vscode.window.showInformationMessage(`CHRONOS MCP v${extVersion} downloaded and SHA-256 verified.`);
                return binaryPath;
            } catch (e) {
                const message = e instanceof Error ? e.message : String(e);
                outputChannel?.appendLine(`Binary download failed: ${message}`);
                vscode.window.showErrorMessage(`CHRONOS download failed: ${message}`);
                return undefined;
            }
        }
    );
}

export function deactivate() {
    rejectAllPending('CHRONOS extension deactivated');
    mcpProcess?.kill();
    mcpProcess = null;
}
