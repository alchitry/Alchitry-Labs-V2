# Alchitry HDL for VS Code

This extension starts the Alchitry Core language server for Lucid, Verilog, SystemVerilog, and Alchitry Constraint (`.acf`) files. It bundles syntax highlighting and provides unified diagnostics, formatting, rename, go-to-definition, references, and document highlights. V2 `.alp` projects load their source files, board, components, IP stubs, and constraints together.

## Develop and test with F5

1. Build the language server from the repository root:

   ```sh
   cargo build -p alchitry_cli
   ```

2. Open `editors/vscode` as a VS Code workspace, run `npm install`, and open the Run and Debug view.
3. Select **Run Alchitry HDL Extension** and press F5. The extension host opens the repository root as its workspace and uses `target/debug/alchitry` automatically.
4. Open a `.alp` project or a `.luc`, `.sv`, `.v`, or `.acf` file in the extension host. Check the Alchitry Project view and Problems panel, then try **Format Document**, rename on a signal/port, go-to-definition/references, and **Alchitry: Build Project**.

If the server binary is elsewhere, set `alchitry.serverPath` to its absolute path. The extension invokes that executable with the `lsp` argument; if the setting is empty, it first looks for this checkout's `target/debug/alchitry`, then falls back to `alchitry` on `PATH`.

## Settings

- `alchitry.top`: optional Lucid top module for elaborated diagnostics.
- `alchitry.lint`: enable SystemVerilog lint findings.
- `alchitry.externs`: paths to external Lucid stubs or source files, relative to the first workspace folder unless absolute.
- `alchitry.project`: select a V2 `.alp` project; when empty, the first project in the workspace is used.
- `alchitry.board`: override the board declared in the project.
- `alchitry.componentPaths`: additional component directories searched after the embedded library.
- `alchitry.vivadoPath`: optional Vivado installation directory or executable.
- `alchitry.iceCubePath`: optional iCEcube2 installation directory.
- `alchitry.iceCubeLicense`: optional iCEcube2 license file.
- `alchitry.tclshPath`: Tcl interpreter used by the iCEcube2 flow (defaults to `tclsh`).
- `alchitry.jobs`: parallel synthesis jobs for iCEcube2.

Use the **Build** status item or **Alchitry: Build Project** to build the open project. Build logs appear in the **Alchitry Build** output channel; use **Alchitry: Cancel Build** to stop a running vendor process. The server stages translated SystemVerilog, XCI files, constraints, and `name_map.json` under the project's `build/` directory. Vendor toolchains are not bundled.

Use **Alchitry: Open Project** or click the project status bar item to choose an `.alp` file. Built-in components open as read-only virtual documents. If no `.alp` file is selected, the server scans workspace folders for `.luc`, `.sv`, `.v`, `.svh`, `.vh`, `.acf`, `.xdc`, `.pcf`, and `.sdc` files, ignoring hidden directories, `target`, and `node_modules`.

## Build and install a VSIX

Run the TypeScript compiler and package the extension:

```sh
npm install
npm run compile
npm run package
```

Install the generated `.vsix` from the Extensions view's **Install from VSIX...** action, or with `code --install-extension alchitry-hdl-0.1.0.vsix`. Install/build `alchitry` separately and set `alchitry.serverPath` when it is not available on `PATH`.