import { invoke, type InvokeArgs } from "@tauri-apps/api/core";

import { create } from "zustand";
import { tf } from "@/lib/i18n";
import type { CommandError } from "@/lib/tauri/generated/CommandError";

export type { CommandError };

export const useCaptureConflict = create<CommandError | null>(() => null);

export function reportCaptureConflict(issue: CommandError) {
  if (
    issue.code === "native_battle_in_use" ||
    issue.code === "native_channel_busy"
  ) {
    useCaptureConflict.setState(issue, true);
  }
}

const BRIDGE_UNAVAILABLE: CommandError = {
  code: "bridge_unavailable",
  messageKey: "Rust bridge unavailable",
  messageArguments: [],
};

/** Tauri rejects with the Rust `CommandError`, or with a JS error when IPC itself fails. */
export function toCommandError(value: unknown): CommandError {
  return typeof value === "object" && value !== null && "messageKey" in value
    ? (value as CommandError)
    : BRIDGE_UNAVAILABLE;
}

/** Formats a Rust `CommandError` (or fallback JS error) for display using `tf`. */
export function formatCommandError(error: unknown): string {
  if (typeof error === "object" && error !== null && "messageKey" in error) {
    const commandError = error as CommandError;
    return tf(commandError.messageKey, commandError.messageArguments ?? []);
  }
  if (error instanceof Error && error.message.trim().length > 0) {
    return error.message;
  }
  const fallback = toCommandError(error);
  return tf(fallback.messageKey, fallback.messageArguments);
}

/** `invoke` whose rejection is always a `CommandError`. */
export async function invokeCommand<T>(
  command: string,
  arguments_?: InvokeArgs,
): Promise<T> {
  try {
    return await invoke<T>(command, arguments_);
  } catch (error) {
    const issue = toCommandError(error);
    reportCaptureConflict(issue);
    throw issue;
  }
}
