import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { message } from "../server/api/client";
import {
  credentialResetsKey,
  credentialResetsOptions,
  credentialUsageKey,
  redeemCredentialReset,
  type ResetCredit,
} from "../server/api/providers";
import { CountdownTooltip } from "./CountdownTooltip";
import { Alert, AlertDescription } from "./ui/alert";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { toast } from "./ui/toast";

/** Provider kinds whose accounts can hold banked resets. */
export const RESET_PROVIDERS = ["codex", "claude"] as const;

function ResetRow({
  credit,
  onUse,
  disabled,
}: {
  credit: ResetCredit;
  /** Missing when resets can only be spent elsewhere: the row then has no button. */
  onUse?: () => void;
  disabled: boolean;
}) {
  const expiresAt =
    credit.expires_at === null ? null : new Date(credit.expires_at * 1000);
  return (
    <li className="flex min-w-0 flex-wrap items-center justify-between gap-x-3 gap-y-2 text-sm">
      <div className="min-w-0">
        <p className="font-medium wrap-break-word">
          {credit.label}
          {credit.remaining > 1 && (
            <span className="font-normal text-muted-foreground">
              {" "}
              · {credit.remaining} left
            </span>
          )}
        </p>
        <p className="text-muted-foreground">
          {expiresAt && Number.isFinite(expiresAt.getTime()) ? (
            <CountdownTooltip
              target={expiresAt}
              prefix="Expires in"
              expiredLabel="Expired"
            />
          ) : (
            "No expiry date"
          )}
          {credit.note && <> · {credit.note}</>}
        </p>
      </div>
      {onUse && (
        <Button
          variant="outline"
          size="sm"
          disabled={!credit.usable || disabled}
          onClick={onUse}
        >
          Reset now
        </Button>
      )}
    </li>
  );
}

/**
 * Banked resets for one credential, each with its expiry date and a button to spend it. When the
 * provider says resets are spent elsewhere, they are only announced.
 */
export function CredentialResets({
  providerId,
  credentialId,
  credentialName,
}: {
  providerId: string;
  credentialId: string;
  credentialName: string;
}) {
  const queryClient = useQueryClient();
  const resets = useQuery(credentialResetsOptions(providerId, credentialId));
  const [target, setTarget] = useState<ResetCredit | null>(null);
  const redeem = useMutation({
    mutationFn: (credit: ResetCredit) =>
      redeemCredentialReset(providerId, credentialId, credit.id),
    onSettled: async () => {
      // Spent or not, the list and the quota windows are out of date now.
      await Promise.all([
        queryClient.invalidateQueries({
          queryKey: credentialResetsKey(providerId),
        }),
        queryClient.invalidateQueries({
          queryKey: credentialUsageKey(providerId),
        }),
      ]);
    },
  });

  if (resets.isError) {
    return (
      <p className="text-sm wrap-break-word text-muted-foreground">
        Resets unavailable: {message(resets.error)}
      </p>
    );
  }
  const credits = resets.data?.credits ?? [];
  const spendIn = resets.data?.spend_in;
  if (credits.length === 0) {
    return resets.data?.note ? (
      <p className="text-sm text-muted-foreground">{resets.data.note}</p>
    ) : null;
  }

  async function use(credit: ResetCredit) {
    try {
      const result = await redeem.mutateAsync(credit);
      setTarget(null);
      toast.add({
        type: result.redeemed ? "success" : "info",
        title: result.redeemed ? "Reset applied" : "Nothing was reset",
        description: result.message,
      });
    } catch {
      // The dialog shows the error and stays open.
    }
  }

  return (
    <section
      className="space-y-2"
      role="group"
      aria-label={`Resets for ${credentialName}`}
    >
      <h3 className="text-sm font-semibold">Limit resets</h3>
      {spendIn && (
        <p className="text-sm text-muted-foreground">
          You have a limit reset available. Spend it in {spendIn}.
        </p>
      )}
      <ul className="space-y-3">
        {credits.map((credit) => (
          <ResetRow
            key={credit.id}
            credit={credit}
            disabled={redeem.isPending}
            onUse={
              spendIn
                ? undefined
                : () => {
                    redeem.reset();
                    setTarget(credit);
                  }
            }
          />
        ))}
      </ul>
      {target && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !redeem.isPending) setTarget(null);
          }}
        >
          <DialogContent showCloseButton={!redeem.isPending}>
            <DialogHeader>
              <DialogTitle>Use this reset?</DialogTitle>
              <DialogDescription>
                “{target.label}” refills the usage windows of {credentialName}{" "}
                right away. It cannot be undone or put back
                {target.expires_at === null
                  ? "."
                  : `, and it would have expired on ${new Date(target.expires_at * 1000).toLocaleDateString()}.`}
              </DialogDescription>
            </DialogHeader>
            {redeem.isError && (
              <Alert variant="destructive">
                <AlertDescription>{message(redeem.error)}</AlertDescription>
              </Alert>
            )}
            <div className="flex gap-2">
              <Button
                disabled={redeem.isPending}
                onClick={() => void use(target)}
              >
                {redeem.isPending ? "Resetting…" : "Use reset"}
              </Button>
              <Button
                variant="outline"
                disabled={redeem.isPending}
                onClick={() => setTarget(null)}
              >
                Cancel
              </Button>
            </div>
          </DialogContent>
        </Dialog>
      )}
    </section>
  );
}
