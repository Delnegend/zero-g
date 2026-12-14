import { FilterGroup } from "@/components/ObservabilityFilters";
import { Button } from "@/components/ui/button";
import { Calendar } from "@/components/ui/calendar";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Progress } from "@/components/ui/progress";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { formatDate, formatDateYMD, formatCountdown } from "@/lib/date";
import type { TokenLimitWindow } from "@/server/api/keys";
import { useForm } from "@tanstack/react-form";
import { CalendarDays, Clock } from "lucide-react";
import { useEffect, useState } from "react";

const TOKEN_FORMAT = new Intl.NumberFormat();

const WINDOW_ITEMS: Array<{ value: string; label: string }> = [
  { value: "__never__", label: "Never (lifetime)" },
  { value: "hourly", label: "Hourly" },
  { value: "daily", label: "Daily" },
  { value: "weekly", label: "Weekly" },
  { value: "monthly", label: "Monthly (30 days)" },
];

const WINDOW_LABELS: Record<TokenLimitWindow, string> = {
  hourly: "Hourly",
  daily: "Daily",
  weekly: "Weekly",
  monthly: "Monthly",
};

export type KeyFormValues = {
  name: string;
  providers: string[];
  models: string[];
  expiresAt: string;
  tokenLimit: string;
  tokenLimitWindow: TokenLimitWindow | null;
};

export function parseTokenLimit(value: string): number | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  if (!/^\d+$/.test(trimmed)) {
    throw new Error("Token limit must be a positive whole number.");
  }
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed) || parsed <= 0) {
    throw new Error("Token limit must be a positive whole number.");
  }
  return parsed;
}

export function localDateTime(seconds: number | null | undefined) {
  if (seconds == null) return "";
  const date = new Date(seconds * 1000);
  const local = new Date(date.getTime() - date.getTimezoneOffset() * 60_000);
  return local.toISOString().slice(0, 19);
}

export function expiration(value: string): number | null {
  if (!value) return null;
  if (
    !/^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):[0-5]\d(?::[0-5]\d)?$/.test(value)
  ) {
    throw new Error("Enter a valid time as HH:MM or HH:MM:SS.");
  }
  const seconds = Math.floor(new Date(value).getTime() / 1000);
  if (!Number.isFinite(seconds) || seconds <= Date.now() / 1000) {
    throw new Error("Expiration must be in the future.");
  }
  return seconds;
}

export function ExpirationStatus({
  expiresAt,
}: {
  expiresAt: number | null | undefined;
}) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (expiresAt == null) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [expiresAt]);
  if (expiresAt == null) return <span>Never expires</span>;
  const date = new Date(expiresAt * 1000);
  const minutes = Math.ceil((date.getTime() - now) / 60_000);
  const relative = formatCountdown(minutes);
  return (
    <Tooltip>
      <TooltipTrigger className="text-left whitespace-nowrap text-muted-foreground underline decoration-dotted underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2">
        {minutes > 0 ? `Expires in ${relative}` : "Expired"}
      </TooltipTrigger>
      <TooltipContent>{date.toLocaleString()}</TooltipContent>
    </Tooltip>
  );
}

export function TokenLimitStatus({
  tokenLimit,
  tokenLimitWindow,
  tokensUsed,
  tokensResetAt,
}: {
  tokenLimit: number | null | undefined;
  tokenLimitWindow: TokenLimitWindow | null | undefined;
  tokensUsed: number;
  tokensResetAt: number | null | undefined;
}) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (tokensResetAt == null) return;
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, [tokensResetAt]);
  if (tokenLimit == null) return null;
  const resetDate =
    tokensResetAt == null ? null : new Date(tokensResetAt * 1000);
  const resetMinutes =
    resetDate == null ? null : Math.ceil((resetDate.getTime() - now) / 60_000);
  const rolledOver = resetMinutes != null && resetMinutes <= 0;
  const effectiveUsed = rolledOver ? 0 : Math.max(0, tokensUsed);
  const exceeded = effectiveUsed >= tokenLimit;
  const percent = Math.min(100, (effectiveUsed / tokenLimit) * 100);
  const windowLabel = tokenLimitWindow
    ? WINDOW_LABELS[tokenLimitWindow]
    : "Lifetime";

  return (
    <div className="mt-2 max-w-md space-y-1.5 text-sm">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-muted-foreground tabular-nums">
        <span className={exceeded ? "font-medium text-destructive" : undefined}>
          {TOKEN_FORMAT.format(effectiveUsed)} /{" "}
          {TOKEN_FORMAT.format(tokenLimit)} tokens
          {exceeded ? " (limit reached)" : ""}
        </span>
        <span>· {windowLabel}</span>
        {resetDate && resetMinutes != null && (
          <>
            <span>·</span>
            <Tooltip>
              <TooltipTrigger className="text-left whitespace-nowrap text-muted-foreground underline decoration-dotted underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2">
                {resetMinutes > 0
                  ? `Resets in ${formatCountdown(resetMinutes)}`
                  : "Reset due"}
              </TooltipTrigger>
              <TooltipContent>{resetDate.toLocaleString()}</TooltipContent>
            </Tooltip>
          </>
        )}
      </div>
      <Progress
        value={percent}
        aria-label="Token limit usage"
        className="gap-0"
      />
    </div>
  );
}

function ExpirationField({
  value,
  onChange,
  disabled,
}: {
  value: string;
  onChange: (value: string) => void;
  disabled: boolean;
}) {
  const [open, setOpen] = useState(false);
  const datePart = value.split("T")[0];
  const date = datePart ? new Date(`${datePart}T12:00:00`) : undefined;
  const selected = date && Number.isFinite(date.getTime()) ? date : undefined;
  const time = value.includes("T") ? value.split("T")[1] : "";
  return (
    <div className="grid gap-2">
      <span className="text-sm font-medium">Expiration (optional)</span>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          render={
            <Button
              type="button"
              variant="outline"
              disabled={disabled}
              aria-label={`Choose expiration date: ${selected ? `${formatDate(selected)} ${time}` : "never expires"}`}
              className="w-full justify-start text-left font-normal"
            />
          }
        >
          <CalendarDays />
          <span className="min-w-0 truncate">
            {selected ? `${formatDate(selected)} · ${time}` : "Never expires"}
          </span>
        </PopoverTrigger>
        <PopoverContent
          align="start"
          className="w-62.5 max-w-[calc(100vw-1rem)] p-0"
        >
          <Calendar
            classNames={{ root: "rdp-root w-full" }}
            mode="single"
            selected={selected}
            defaultMonth={selected}
            onSelect={(day) => {
              if (day) onChange(`${formatDateYMD(day)}T${time || "23:59:59"}`);
            }}
          />
          <Label className="mx-3 flex items-center justify-between gap-3 border-t pt-3 text-sm">
            Time (local)
            <div className="relative flex items-center">
              <Input
                className="h-8 w-32 pr-7 font-mono text-xs"
                type="time"
                step="1"
                aria-label="Time (24-hour)"
                placeholder="HH:MM:SS"
                disabled={disabled || !selected}
                value={time}
                onChange={(event) =>
                  onChange(`${datePart}T${event.target.value}`)
                }
              />
              <Clock
                aria-hidden="true"
                className="pointer-events-none absolute right-2 size-3.5 text-muted-foreground"
              />
            </div>
          </Label>
          <div className="flex justify-between gap-2 px-3 pb-3">
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={disabled || !selected}
              onClick={() => {
                onChange("");
                setOpen(false);
              }}
            >
              Clear expiration
            </Button>
            <Button type="button" size="sm" onClick={() => setOpen(false)}>
              Done
            </Button>
          </div>
        </PopoverContent>
      </Popover>
    </div>
  );
}

export function KeyForm({
  defaultValues,
  submitLabel,
  busy,
  optionsUnavailable,
  providers,
  catalogProviders,
  onCancel,
  onSubmit,
}: {
  defaultValues: KeyFormValues;
  submitLabel: string;
  busy: boolean;
  optionsUnavailable: boolean;
  providers: Array<{ id: string; name: string }>;
  catalogProviders: Array<{
    id: string;
    name: string;
    models: Array<{ model: { id: string } }>;
  }>;
  onCancel: () => void;
  onSubmit: (value: KeyFormValues) => void;
}) {
  const form = useForm({
    defaultValues,
    onSubmit: ({ value }) => onSubmit(value),
  });

  return (
    <form
      className="grid gap-5"
      onSubmit={(event) => {
        event.preventDefault();
        void form.handleSubmit();
      }}
    >
      <form.Field name="name">
        {(field) => (
          <Label className="block text-sm font-medium">
            Name
            <Input
              className="mt-1"
              disabled={busy}
              required
              value={field.state.value}
              onBlur={field.handleBlur}
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </Label>
        )}
      </form.Field>
      <div>
        <p className="text-xs text-muted-foreground">
          Select none to allow all providers.
        </p>
        <form.Field name="providers">
          {(field) => (
            <FilterGroup
              title="Providers"
              values={providers.map((p) => p.id)}
              identities={providers}
              selected={field.state.value}
              onChange={(nextProviders) => {
                field.handleChange(nextProviders);
                if (nextProviders.length > 0) {
                  const validModels = new Set(
                    catalogProviders
                      .filter((p) => nextProviders.includes(p.id))
                      .flatMap((p) => p.models.map((m) => m.model.id)),
                  );
                  form.setFieldValue("models", (prev) =>
                    prev.filter((id) => validModels.has(id)),
                  );
                }
              }}
              defaultOpen
              disabled={busy}
            />
          )}
        </form.Field>
      </div>
      <div>
        <p className="text-xs text-muted-foreground">
          Select none to allow all models. Model IDs are upstream IDs.
        </p>
        <form.Subscribe selector={(state) => state.values.providers}>
          {(selectedProviders) => {
            const availableModels = [
              ...new Set(
                catalogProviders
                  .filter(
                    (provider) =>
                      selectedProviders.length === 0 ||
                      selectedProviders.includes(provider.id),
                  )
                  .flatMap((provider) =>
                    provider.models.map((model) => model.model.id),
                  ),
              ),
            ];
            return (
              <form.Field name="models">
                {(field) => (
                  <FilterGroup
                    title="Models"
                    values={availableModels}
                    selected={field.state.value}
                    onChange={field.handleChange}
                    defaultOpen
                    disabled={busy}
                  />
                )}
              </form.Field>
            );
          }}
        </form.Subscribe>
      </div>
      {!catalogProviders.some((provider) => provider.models.length > 0) && (
        <p className="text-sm text-muted-foreground">
          No models found in the catalog. Selecting no models allows all models.
        </p>
      )}
      <form.Field name="expiresAt">
        {(field) => (
          <ExpirationField
            value={field.state.value}
            onChange={field.handleChange}
            disabled={busy}
          />
        )}
      </form.Field>
      <div className="grid items-end gap-3 sm:grid-cols-2">
        <form.Field name="tokenLimit">
          {(field) => (
            <div className="grid gap-1.5">
              <Label htmlFor="key-token-limit" className="text-sm font-medium">
                Token limit
              </Label>
              <Input
                id="key-token-limit"
                className="tabular-nums"
                type="number"
                inputMode="numeric"
                min={1}
                step={1}
                placeholder="Unlimited"
                disabled={busy}
                value={field.state.value}
                onBlur={field.handleBlur}
                onChange={(event) => {
                  const next = event.target.value;
                  field.handleChange(next);
                  if (!next.trim()) {
                    form.setFieldValue("tokenLimitWindow", null);
                  }
                }}
              />
            </div>
          )}
        </form.Field>
        <form.Subscribe selector={(state) => state.values.tokenLimit.trim()}>
          {(trimmedLimit) => (
            <div className="grid gap-1.5">
              <Label
                htmlFor="key-token-limit-window"
                className="text-sm font-medium"
              >
                Reset window
              </Label>
              <form.Field name="tokenLimitWindow">
                {(field) => (
                  <Select
                    items={WINDOW_ITEMS}
                    value={field.state.value ?? "__never__"}
                    disabled={busy || !trimmedLimit}
                    onValueChange={(value) =>
                      field.handleChange(
                        !value || value === "__never__"
                          ? null
                          : (value as TokenLimitWindow),
                      )
                    }
                  >
                    <SelectTrigger
                      id="key-token-limit-window"
                      className="w-full data-[size=default]:h-9"
                    >
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {WINDOW_ITEMS.map(({ value, label }) => (
                        <SelectItem key={value} value={value}>
                          {label}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                )}
              </form.Field>
            </div>
          )}
        </form.Subscribe>
      </div>
      <div className="flex flex-wrap gap-2">
        <Button
          type="button"
          variant="outline"
          disabled={busy}
          onClick={onCancel}
        >
          Cancel
        </Button>
        <Button type="submit" disabled={busy || optionsUnavailable}>
          {busy ? "Working…" : submitLabel}
        </Button>
      </div>
    </form>
  );
}
