import { ResponseBody } from "@/components/ResponseBody";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Drawer,
  DrawerClose,
  DrawerContent,
  DrawerDescription,
  DrawerFooter,
  DrawerHeader,
  DrawerTitle,
} from "@/components/ui/drawer";
import { formatTimestamp } from "@/lib/date";
import { LogsTable } from "@/components/LogsTable";
import { jsonTheme } from "@/components/HighlightedJson";
import { RequestBody } from "@/components/RequestBody";
import {
  getLog,
  logsQueryOptions,
  observabilityQueryOptions,
  type DashboardRange,
  type Log,
  type ObservabilityFilterValues,
  type LogsQuery,
} from "@/server/api/observability";
import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { useCallback, useMemo, useRef, useState, type RefObject } from "react";
import type { LogList } from "@/server/api/observability";
import type { LogEntry } from "@/server/api/generated/schemas";

export const number = new Intl.NumberFormat();

export function formatTokens(value: number | null): string {
  return value == null ? "Unknown" : number.format(value);
}

export function useObservability(filters: ObservabilityFilterValues = {}) {
  const [range, setRange] = useState<DashboardRange>({
    kind: "preset",
    value: "24h",
  });
  const {
    data,
    error: queryError,
    isFetching: loading,
    refetch,
  } = useQuery(observabilityQueryOptions(range, filters));
  const error =
    !loading && queryError
      ? queryError instanceof Error
        ? queryError.message
        : "Unable to load observability data."
      : null;
  return { range, setRange, data, loading, refetch, error };
}

export function useRequestLogs(
  filters: ObservabilityFilterValues,
  paging: Pick<LogsQuery, "page" | "limit" | "search" | "sort">,
) {
  const {
    data,
    error: queryError,
    isFetching: loading,
    refetch,
    isPlaceholderData,
  } = useQuery(logsQueryOptions(filters, paging));
  const error =
    !loading && queryError
      ? queryError instanceof Error
        ? queryError.message
        : "Unable to load observability data."
      : null;
  const [selectedId, setSelectedId] = useState<Log["id"] | null>(null);
  const detailsTrigger = useRef<HTMLButtonElement>(null);
  const selectLog = useCallback((id: Log["id"], trigger: HTMLButtonElement) => {
    detailsTrigger.current = trigger;
    setSelectedId(id);
  }, []);

  const selected = data?.logs.find((log) => log.id === selectedId);
  const detail = useQuery({
    queryKey: ["observability-log", selectedId],
    queryFn: ({ signal }) => getLog(signal, selectedId!),
    enabled: selectedId != null,
    retry: false,
    gcTime: 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  return {
    data,
    isPlaceholderData,
    loading,
    refetch,
    error,
    selected,
    detail,
    setSelectedId,
    detailsTrigger,
    selectLog,
  };
}

export function ObservabilityError({
  error,
  refetch,
}: {
  error: string | null;
  refetch: () => unknown;
}) {
  return (
    <>
      {error && (
        <Alert variant="destructive" className="mb-6">
          <AlertDescription>
            Unable to load observability data: {error}.{" "}
            <button
              type="button"
              className="font-medium underline underline-offset-4"
              onClick={() => void refetch()}
            >
              Try again
            </button>
          </AlertDescription>
        </Alert>
      )}
    </>
  );
}

type RequestLogsProps = {
  data: LogList | undefined;
  selected: Log | undefined;
  detail: UseQueryResult<LogEntry, Error>;
  setSelectedId: (id: Log["id"] | null) => void;
  detailsTrigger: RefObject<HTMLButtonElement | null>;
  selectLog: (id: Log["id"], trigger: HTMLButtonElement) => void;
  paging: Pick<LogsQuery, "page" | "limit" | "search" | "sort">;
  onPagingChange: (
    paging: Partial<Pick<LogsQuery, "page" | "limit" | "search" | "sort">>,
  ) => void;
};

export function RequestLogs({
  data,
  selected,
  detail,
  setSelectedId,
  detailsTrigger,
  selectLog,
  paging,
  onPagingChange,
}: RequestLogsProps) {
  const providers = data?.filter_options.providers;
  const providerNames = useMemo(
    () => new Map(providers?.map(({ id, name }) => [id, name])),
    [providers],
  );
  return (
    <>
      <LogsTable
        logs={data?.logs ?? []}
        providerNames={providerNames}
        total={data?.total ?? 0}
        paging={paging}
        onPagingChange={onPagingChange}
        onSelect={selectLog}
      />
      <Drawer
        open={selected != null}
        onOpenChange={(open) => {
          if (!open) setSelectedId(null);
        }}
        swipeDirection="right"
        showSwipeHandle
      >
        <DrawerContent
          finalFocus={detailsTrigger}
          className="data-[swipe-axis=x]:[--drawer-content-width:min(100vw,48rem)] sm:data-[swipe-axis=x]:[--drawer-content-width:min(100vw,48rem)]"
        >
          {selected && (
            <>
              <DrawerHeader>
                <DrawerTitle>Request details</DrawerTitle>
                <DrawerDescription className="break-all">
                  {providerNames.get(selected.provider) ?? selected.provider} /{" "}
                  {selected.model} · {formatTimestamp(selected.created_at)} · ID{" "}
                  {selected.id}
                </DrawerDescription>
              </DrawerHeader>
              <div className="min-h-0 overflow-y-auto overscroll-contain p-4">
                <dl className="grid min-w-0 grid-cols-2 gap-x-4 gap-y-2 text-sm sm:grid-cols-[minmax(0,1.5fr)_minmax(0,0.6fr)_minmax(0,0.8fr)_minmax(0,1fr)]">
                  <div className="min-w-0">
                    <dt className="text-muted-foreground">Path</dt>
                    <dd className="font-mono break-all">{selected.path}</dd>
                  </div>
                  <div className="min-w-0">
                    <dt className="text-muted-foreground">Status</dt>
                    <dd>{selected.status}</dd>
                  </div>
                  <div className="min-w-0">
                    <dt className="text-muted-foreground">Latency</dt>
                    <dd>{number.format(selected.latency_ms)} ms</dd>
                  </div>
                  <div className="min-w-0">
                    <dt className="text-muted-foreground">Tokens</dt>
                    <dd className="wrap-break-word">
                      {formatTokens(selected.input_tokens)} in ·{" "}
                      {formatTokens(selected.output_tokens)} out
                    </dd>
                  </div>
                  <div className="col-span-2 min-w-0">
                    <dt className="text-muted-foreground">Virtual key</dt>
                    <dd className="wrap-break-word">
                      {selected.virtual_key_name ??
                        selected.virtual_key_id ??
                        "Unknown"}
                    </dd>
                  </div>
                  <div className="col-span-2 min-w-0">
                    <dt className="text-muted-foreground">
                      Provider credential
                    </dt>
                    <dd className="wrap-break-word">
                      {selected.credential_name ??
                        selected.credential_id ??
                        "Unknown"}
                    </dd>
                  </div>
                </dl>
                {detail.isPending ? (
                  <p className="mt-5" role="status">
                    Loading request details…
                  </p>
                ) : detail.error ? (
                  <Alert variant="destructive" className="mt-5">
                    <AlertDescription>
                      Unable to load request details.{" "}
                      <button
                        type="button"
                        className="underline"
                        onClick={() => void detail.refetch()}
                      >
                        Try again
                      </button>
                    </AlertDescription>
                  </Alert>
                ) : (
                  detail.data &&
                  (detail.data.request_body == null ||
                  detail.data.response_body == null ? (
                    <p
                      role="status"
                      className="mt-6 text-sm text-muted-foreground"
                    >
                      The prompt and response for this request have expired.
                      They are kept for the number of days set under Settings,
                      Prompts and responses.
                    </p>
                  ) : (
                    <>
                      <style>{jsonTheme}</style>
                      <div className="mt-5 grid min-w-0 grid-cols-1 gap-4 lg:grid-cols-2">
                        <div className="min-w-0">
                          <h3 className="mb-2 text-sm font-medium">
                            Request body
                          </h3>
                          <RequestBody body={detail.data.request_body} />
                        </div>
                        <ResponseBody
                          key={selected.id}
                          body={detail.data.response_body}
                          status={selected.status}
                        />
                      </div>
                    </>
                  ))
                )}
              </div>
              <DrawerFooter>
                <DrawerClose render={<Button variant="outline" />}>
                  Close
                </DrawerClose>
              </DrawerFooter>
            </>
          )}
        </DrawerContent>
      </Drawer>
    </>
  );
}
