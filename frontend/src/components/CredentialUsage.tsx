import { useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { RefreshCw } from "lucide-react";
import { formatCountdown } from "@/lib/date";
import { message } from "../server/api/client";
import {
  credentialUsageOptions,
  type QuotaWindow,
} from "../server/api/providers";
import { Button } from "./ui/button";
import { Progress } from "./ui/progress";
import { CredentialResets, RESET_PROVIDERS } from "./CredentialResets";
import { CredentialUsageSkeleton } from "./providers/ProviderSkeletons";
import { Tooltip, TooltipContent, TooltipTrigger } from "./ui/tooltip";

export const USAGE_PROVIDERS = [
  "agy",
  "codex",
  "claude",
  "go",
  "zen",
  "openrouter",
  "codev",
] as const;
function ResetTime({ reset }: { reset: Date }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);
  const minutes = Math.ceil((reset.getTime() - now) / 60_000);
  const relative = formatCountdown(minutes);
  return (
    <Tooltip>
      <TooltipTrigger className="text-left whitespace-nowrap text-muted-foreground underline decoration-dotted underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2">
        {minutes > 0 ? `Resets in ${relative}` : "Reset due"}
      </TooltipTrigger>
      <TooltipContent>{reset.toLocaleString()}</TooltipContent>
    </Tooltip>
  );
}

function WindowUsage({ window }: { window: QuotaWindow }) {
  const value = window.remaining_percent;
  const known =
    value !== null && Number.isFinite(value) && value >= 0 && value <= 100;
  const percent = known ? `${Number(value.toFixed(1))}%` : "Unknown";
  const reset =
    window.reset_at === null ? null : new Date(window.reset_at * 1000);

  return (
    <div className="grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-1.5 text-sm @md:col-span-4 @md:grid-cols-subgrid">
      <p className="min-w-0 font-medium wrap-break-word">{window.label}</p>
      {known && (
        <Progress
          value={value}
          aria-label={`${window.label} remaining`}
          className="col-span-2 row-start-2 gap-0 @md:col-span-1 @md:col-start-2 @md:row-start-1"
        />
      )}
      <p className="col-start-2 row-start-1 text-muted-foreground tabular-nums @md:col-start-3">
        {percent} left
      </p>
      {reset && Number.isFinite(reset.getTime()) && (
        <div className="col-span-2 row-start-3 @md:col-span-1 @md:col-start-4 @md:row-start-1">
          <ResetTime reset={reset} />
        </div>
      )}
    </div>
  );
}

export function CredentialUsage({
  providerId,
  credentialId,
  credentialName,
  providerKind,
  connected,
}: {
  providerId: string;
  credentialId: string;
  credentialName: string;
  providerKind: string;
  connected: boolean;
}) {
  const usage = useQuery(
    credentialUsageOptions(providerId, credentialId, connected),
  );

  return (
    <div
      className="@container w-full min-w-0 space-y-2"
      aria-label={`Usage for ${credentialName}`}
    >
      {connected && usage.isPending && (
        <CredentialUsageSkeleton
          balance={providerKind === "zen" || providerKind === "openrouter"}
          grouped={
            providerKind === "agy" ||
            providerKind === "claude" ||
            providerKind === "codev"
          }
        />
      )}
      {connected && usage.isError && (
        <p className="text-sm wrap-break-word text-destructive" role="alert">
          {usage.data ? "Refresh failed" : "Usage unavailable"}:{" "}
          {message(usage.error)}
        </p>
      )}
      {connected &&
        usage.data?.kind === "quota" &&
        (usage.data.windows.length ? (
          <div className="space-y-3 @md:grid @md:grid-cols-[fit-content(9rem)_minmax(0,1fr)_max-content_minmax(11rem,max-content)] @md:gap-x-3">
            {usage.data.windows.map((window, index) => (
              <WindowUsage key={`${window.label}-${index}`} window={window} />
            ))}
          </div>
        ) : (
          <p className="text-sm text-muted-foreground">
            No quota windows available.
          </p>
        ))}
      {connected && usage.data?.kind === "grouped_quota" && (
        <div className="space-y-4 @md:grid @md:grid-cols-[fit-content(9rem)_minmax(0,1fr)_max-content_minmax(11rem,max-content)] @md:gap-x-3">
          {usage.data.groups.map((group, index) => (
            <section
              key={`${group.label}-${index}`}
              role="group"
              aria-label={group.label}
              className="space-y-2 @md:col-span-4 @md:grid @md:grid-cols-subgrid"
            >
              <h3 className="text-sm font-semibold @md:col-span-4">
                {group.label}
              </h3>
              <div className="space-y-3 @md:col-span-4 @md:grid @md:grid-cols-subgrid">
                {group.windows.map((window, windowIndex) => (
                  <WindowUsage
                    key={`${window.label}-${windowIndex}`}
                    window={window}
                  />
                ))}
              </div>
            </section>
          ))}
        </div>
      )}
      {connected && usage.data?.kind === "balance" && (
        <p className="text-sm">
          <span className="text-muted-foreground">Balance: </span>
          <span className="font-semibold">
            {new Intl.NumberFormat(undefined, {
              style: "currency",
              currency: usage.data.currency,
            }).format(usage.data.amount)}
          </span>
        </p>
      )}
      {connected &&
        // A failed usage call usually means the login is bad, so the resets
        // call fails for the same reason. Show one error, not two. (If old
        // usage data is still on screen the failure is a refresh blip, so
        // keep the resets visible.)
        !(usage.isError && !usage.data) &&
        RESET_PROVIDERS.includes(
          providerKind as (typeof RESET_PROVIDERS)[number],
        ) && (
          <CredentialResets
            providerId={providerId}
            credentialId={credentialId}
            credentialName={credentialName}
          />
        )}
    </div>
  );
}

export function CredentialUsageRefreshButton({
  providerId,
  credentialId,
  connected = true,
  disabled = false,
}: {
  providerId: string;
  credentialId: string;
  connected?: boolean;
  disabled?: boolean;
}) {
  const usage = useQuery(
    credentialUsageOptions(providerId, credentialId, connected),
  );

  if (!connected || (!usage.data && !usage.isError)) {
    return null;
  }

  const label = usage.isFetching
    ? usage.isError
      ? "Retrying…"
      : "Refreshing…"
    : usage.isError
      ? "Retry"
      : "Refresh usage";

  return (
    <Button
      variant="outline"
      size="icon"
      tooltip={label}
      label={label}
      disabled={disabled || usage.isFetching}
      onClick={() => void usage.refetch()}
    >
      <RefreshCw
        aria-hidden="true"
        className={
          usage.isFetching ? "animate-spin motion-reduce:animate-none" : ""
        }
      />
    </Button>
  );
}
