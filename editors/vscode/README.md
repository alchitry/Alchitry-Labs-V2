# Alchitry HDL for VS Code

This extension starts the Alchitry Core language server for Lucid, Verilog, and SystemVerilog files. It bundles syntax highlighting for all three languages and provides unified diagnostics, formatting, rename, go-to-definition, references, and document highlights.

## Develop and test with F5

1. Build the language server from the repository root:

   ```sh
   cargo build -p alchitry_cli
   ```

2. Open `editors/vscode` as a VS Code workspace, run `npm install`, and open the Run and Debug view.
3. Select **Run Alchitry HDL Extension** and press F5. The extension host opens the repository root as its workspace and uses `target/debug/alchitry` automatically.
4. Open a `.luc`, `.sv`, or `.v` file in the extension host. Check the Problems panel, then try **Format Document**, rename on a signal or module, and go-to-definition/references.

If the server binary is elsewhere, set `alchitry.serverPath` to its absolute path. The extension invokes that executable with the `lsp` argument; if the setting is empty, it first looks for this checkout's `target/debug/alchitry`, then falls back to `alchitry` on `PATH`.

## Settings

- `alchitry.top`: optional Lucid top module for elaborated diagnostics.
- `alchitry.lint`: enable SystemVerilog lint findings.
- `alchitry.externs`: paths to external Lucid stubs or source files, relative to the first workspace folder unless absolute.

The server scans workspace folders for `.luc`, `.sv`, `.v`, `.svh`, and `.vh` files, ignoring hidden directories, `target`, and `node_modules`.

## Build and install a VSIX

Run the TypeScript compiler and package the extension:

```sh
npm install
npm run compile
npm run package
```

Install the generated `.vsix` from the Extensions view's **Install from VSIX...** action, or with `code --install-extension alchitry-hdl-0.1.0.vsix`. Install/build `alchitry` separately and set `alchitry.serverPath` when it is not available on `PATH`.