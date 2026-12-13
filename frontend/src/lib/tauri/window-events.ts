import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import { reportCaptureConflict, toCommandError } from "./command-error";

const MAIN_DPS_CONFIRMATION_REQUESTED_EVENT = "main-dps-confirmation-requested";
const CONSOLE_NAVIGATE_EVENT = "console-navigate";
const CONSOLE_COMMAND_PALETTE_OPEN_EVENT = "console-command-palette-open";

export function subscribeMainDpsConfirmationRequested(
  onRequested: (payload: "start" | "reset") => void,
): Promise<UnlistenFn> {
  return listen<unknown>(MAIN_DPS_CONFIRMATION_REQUESTED_EVENT, (event) => {
    if (event.payload === "start" || event.payload === "reset") {
      onRequested(event.payload);
    } else {
      reportCaptureConflict(toCommandError(event.payload));
    }
  });
}

export function subscribeConsoleNavigate(
  onNavigate: (payload: string) => void,
): Promise<UnlistenFn> {
  return listen<string>(CONSOLE_NAVIGATE_EVENT, (event) => {
    onNavigate(event.payload);
  });
}

export function subscribeConsoleCommandPaletteOpen(
  onOpen: () => void,
): Promise<UnlistenFn> {
  return listen(CONSOLE_COMMAND_PALETTE_OPEN_EVENT, () => {
    onOpen();
  });
}
