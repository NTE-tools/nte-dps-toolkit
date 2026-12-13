import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { invokeCommand, useCaptureConflict } from "./command-error";
import { subscribeMainDpsConfirmationRequested } from "./window-events";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

describe("native battle recording conflict", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useCaptureConflict.setState(null, true);
  });
  it.each(["native_battle_in_use", "native_channel_busy"])(
    "opens the dialog for %s without retrying",
    async (code) => {
      const issue = { code, messageKey: "busy", messageArguments: [] };
      vi.mocked(invoke).mockRejectedValueOnce(issue);
      await expect(invokeCommand("start_main_dps_capture")).rejects.toBe(issue);
      expect(useCaptureConflict.getState()).toBe(issue);
      useCaptureConflict.setState(null, true);
      expect(invoke).toHaveBeenCalledTimes(1);
    },
  );
  it("preserves ordinary local errors without blaming another tool", async () => {
    const issue = {
      code: "capture_already_running",
      messageKey: "busy",
      messageArguments: [],
    };
    vi.mocked(invoke).mockRejectedValueOnce(issue);
    await expect(invokeCommand("start_hud_capture")).rejects.toBe(issue);
    expect(useCaptureConflict.getState()).toBeNull();
  });
  it("routes hotkey conflicts to the same dialog, never to reset or start", async () => {
    const confirm = vi.fn();
    await subscribeMainDpsConfirmationRequested(confirm);
    const callback = vi.mocked(listen).mock.calls[0][1];
    const issue = {
      code: "native_battle_in_use",
      messageKey: "busy",
      messageArguments: [],
    };
    const event = { event: "main-dps-confirmation-requested", id: 1 };
    callback({ ...event, payload: issue });
    expect(useCaptureConflict.getState()).toBe(issue);
    expect(confirm).not.toHaveBeenCalled();
    callback({ ...event, payload: "start" });
    callback({ ...event, payload: "reset" });
    expect(confirm.mock.calls).toEqual([["start"], ["reset"]]);
    expect(invoke).not.toHaveBeenCalled();
  });
});
