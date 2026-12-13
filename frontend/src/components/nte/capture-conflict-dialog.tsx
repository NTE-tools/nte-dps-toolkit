import {
  AlertDialog,
  AlertDialogBackdrop,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogPopup,
  AlertDialogPortal,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { t, tf, useFrontendLanguage } from "@/lib/i18n";
import { useCaptureConflict } from "@/lib/tauri/command-error";

export function CaptureConflictDialog() {
  const issue = useCaptureConflict();
  useFrontendLanguage();
  if (!issue) return null;
  return (
    <AlertDialog
      open
      onOpenChange={(open) => {
        if (!open) useCaptureConflict.setState(null, true);
      }}
    >
      <AlertDialogPortal>
        <AlertDialogBackdrop className="z-[70]" />
        <AlertDialogPopup className="top-1/2 left-1/2 z-[71] w-[calc(100vw-2rem)] max-w-md -translate-x-1/2 -translate-y-1/2 rounded-xl border bg-background p-5 shadow-xl">
          <AlertDialogTitle>
            {issue.code === "native_battle_in_use"
              ? t("Battle recording in use")
              : t("Game connection in use")}
          </AlertDialogTitle>
          <AlertDialogDescription className="mt-2">
            {tf(issue.messageKey, issue.messageArguments)}
          </AlertDialogDescription>
          <div className="mt-5 flex justify-end">
            <AlertDialogClose render={<Button autoFocus />}>
              {t("Close")}
            </AlertDialogClose>
          </div>
        </AlertDialogPopup>
      </AlertDialogPortal>
    </AlertDialog>
  );
}
