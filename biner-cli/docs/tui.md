# Interactive Biner workflow

Run `biner` in a terminal, or use `biner tui --project /path/to/workspace` to choose an exact directory. Both stdin and stdout must be terminals. Bare non-interactive invocations retain the CLI help behavior; scripts should use explicit commands such as `biner next --project /path/to/workspace --json`.

Home shows the working directory, resolved project root when different, project and target, current sprint and phase, and the next safe action. When no app marker is found, Biner stays in the current folder. It does not search sibling folders or make a project by opening Home. Arrow to an unavailable action and use Tab to read why it cannot run.

## Keys

| Key | Action |
| --- | --- |
| ↑ / ↓, Enter | Move and open the selected action. |
| Tab | Show selection details at compact widths; return to the action list before applying a plan. In forms, move between fields. |
| PgUp / PgDn | Scroll details, or move through a compact action list. |
| Space | Cycle a choice in a form or toggle a selected optional rule. |
| Esc / H / Ctrl+C | Cancel or go back / Home / exit. Esc on Home also exits. H is ordinary text inside a form. |
| W / M | Switch the directory for this Biner session only / view the read-only workflow map. |
| R / O / Q | Open Rules Library / OMP context / Visual Standards. |
| A / E / S | Add an item, edit it or save a preset, when advertised. In a discovery prompt, S saves a printable file. |
| D / P | Choose reference storage / preview selected images or a study, when advertised. |
| C / J | Copy visible prompt or context / open the available JSON representation. |
| Ctrl+R | Reload the current workspace and rebuild a navigable page. |

At 80×24, Biner uses one pane; at 96 columns and up, the action list and details sit side by side. Set `NO_COLOR=1` for an uncolored terminal. Unavailable actions and failures are labeled in text.

## Common journeys

- **Empty folder:** open Discovery, select an entry point, and write who you can reach. Use C to copy the resulting prompt or S to save a new project-relative `.md` or `.txt` file. To print without the TUI, use `biner discover --mode no-idea --reach 'People I can interview this week'`. No paste or copy implies validation or grants permission to build.
- **Adopt or initialize:** choose Start or adopt a project. Preview a HANDOFF import, select the owner decision and any conflict policy, then explicitly apply the displayed plan. For a legacy migration, preview the mapping and approve the displayed digest; the original files stay intact. For a new project, select a platform and name before initializing.
- **Resume:** Home only offers Resume when the workspace resolver finds eligible work. Open the recorded phase; if the sprint is paused, explicitly resume it. Sprint actions use the observed revision. If another process or a branch switch changes the workspace, reopen the action with the fresh state. Interrupted changes are reviewed under Inspect project files when recovery is available. The workflow map does not bypass gates.
- **Verify:** enter the command that actually ran, its exit code, a project-relative evidence file, and the observed outcome. Biner records the check rather than executing the entered text. Accept is a separate action; navigation, preview and copying never advance a brief. Closing with an outcome never deploys, submits or uploads anything.
- **Edit rules or prompts:** press E on an appropriate library page. `VISUAL` takes precedence over `EDITOR`; set it to an executable path, not a shell command line. Biner restores normal terminal input before opening the editor and reloads the workspace afterward. Rule edits use the CLI's validation. Use O and J to inspect the live rule decisions and resolved handoff context.
- **Reference and study previews:** press P where shown to open the selected images or export the original before/after study and open its local files. If no viewer is available, inspect the reported local paths. Switching storage and viewing an image never uploads content. A practice review cannot satisfy release checks.
