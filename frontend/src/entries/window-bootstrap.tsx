import { StrictMode, type ReactNode } from "react";
import { createRoot } from "react-dom/client";

import { CaptureConflictDialog } from "@/components/nte/capture-conflict-dialog";
import { WindowMotionBoundary } from "@/components/nte/window-motion-boundary";
import { TooltipProvider } from "@/components/ui/tooltip";
import { bootstrapCharacterAvatarCatalog } from "@/lib/character-avatar";
import { bootstrapSettingsPresentation } from "@/lib/settings-presentation";
import { revealPrimaryWindowAfterFirstPaint } from "@/lib/tauri/window-ready";

import "@/index.css";

export interface WindowBootstrapOptions {
  windowRoute: string;
  characterAvatars?: boolean;
}

export function renderWindow(
  content: ReactNode,
  options: WindowBootstrapOptions,
): void {
  document.documentElement.dataset.windowRoute = options.windowRoute;
  bootstrapSettingsPresentation();
  const suppressBrowserContextMenu = (event: Event) => {
    const target = event.target;
    if (
      target instanceof HTMLInputElement ||
      target instanceof HTMLTextAreaElement ||
      (target instanceof HTMLElement && target.isContentEditable)
    ) {
      return;
    }
    event.preventDefault();
  };
  window.addEventListener("contextmenu", suppressBrowserContextMenu, true);
  if (import.meta.hot) {
    import.meta.hot.dispose(() =>
      window.removeEventListener(
        "contextmenu",
        suppressBrowserContextMenu,
        true,
      ),
    );
  }

  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <TooltipProvider>
        <WindowMotionBoundary>
          {content}
          <CaptureConflictDialog />
        </WindowMotionBoundary>
      </TooltipProvider>
    </StrictMode>,
  );
  void revealPrimaryWindowAfterFirstPaint().catch((error: unknown) => {
    console.error("show main DPS after the frontend first paint failed", error);
  });

  if (options.characterAvatars !== false) {
    void bootstrapCharacterAvatarCatalog().catch((error: unknown) => {
      console.error("load runtime character avatar catalog failed", error);
    });
  }
}
