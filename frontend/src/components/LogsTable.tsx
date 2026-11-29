import { useMemo } from "react";
import {
  flexRender,
  tableFeatures,
  columnFilteringFeature,
  columnVisibilityFeature,
  globalFilteringFeature,
  rowPaginationFeature,
  rowSortingFeature,
  createFilteredRowModel,
  createPaginatedRowModel,
  createSortedRowModel,
  sortFn_alphanumeric,
  sortFn_text,
  useTable,
  type ColumnDef,
  type SortingState,
} from "@tanstack/react-table";
import { formatDistanceToNow, formatTimestamp } from "@/lib/date";
import { ArrowUpDown, ChevronLeft, ChevronRight, Search } from "lucide-react";
import type { Log, LogsQuery, LogsSort } from "@/server/api/observability";
import { Button } from "./ui/button";
import { Card } from "./ui/card";
import { Input } from "./ui/input";
import { Pagination, PaginationContent, PaginationItem } from "./ui/pagination";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "./ui/select";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "./ui/table";

const features = tableFeatures({
  columnFilteringFeature,
  columnVisibilityFeature,
  globalFilteringFeature,
  rowSortingFeature,
  rowPaginationFeature,
  filteredRowModel: createFilteredRowModel(),
  sortedRowModel: createSortedRowModel(),
  paginatedRowModel: createPaginatedRowModel(),
  sortFns: { alphanumeric: sortFn_alphanumeric, text: sortFn_text },
});

const number = new Intl.NumberFormat();
const sortOptions = [
  { value: "recent", label: "Recent first" },
  { value: "created_at:desc", label: "Time: newest" },
  { value: "created_at:asc", label: "Time: oldest" },
  { value: "model:asc", label: "Model: A–Z" },
  { value: "model:desc", label: "Model: Z–A" },
  { value: "status:asc", label: "Status: low to high" },
  { value: "status:desc", label: "Status: high to low" },
  { value: "latency_ms:asc", label: "Latency: low to high" },
  { value: "latency_ms:desc", label: "Latency: high to low" },
  { value: "path:asc", label: "Path: A–Z" },
  { value: "path:desc", label: "Path: Z–A" },
];
const pageSizes = [20, 50, 100, 200];

/** Standard page sizes, plus the current one when a URL selected another. */
function pageSizeOptions(limit: number) {
  return (pageSizes.includes(limit) ? pageSizes : [limit, ...pageSizes]).map(
    (size) => ({ value: String(size), label: String(size) }),
  );
}

function relativeDate(value: number): string {
  const date = new Date(value * 1000);
  return Number.isNaN(date.getTime())
    ? "Unknown time"
    : formatDistanceToNow(date, { addSuffix: true });
}

/** The name the path filter groups this request under, else its raw path. */
function requestType(log: Log): string {
  return log.endpoint ?? log.path;
}

function tokenCount(log: Log): string {
  if (log.input_tokens == null && log.output_tokens == null) return "Unknown";
  return `${log.input_tokens == null ? "?" : number.format(log.input_tokens)} in / ${log.output_tokens == null ? "?" : number.format(log.output_tokens)} out`;
}

function statusColor(status: number): string {
  return status >= 400
    ? "bg-destructive"
    : status >= 200
      ? "bg-teal-500"
      : "bg-muted-foreground";
}

export function LogsTable({
  logs,
  onSelect,
  total,
  paging,
  onPagingChange,
  providerNames,
}: {
  logs: Log[];
  onSelect: (id: Log["id"], trigger: HTMLButtonElement) => void;
  total: number;
  paging: Pick<LogsQuery, "page" | "limit" | "search" | "sort">;
  onPagingChange: (
    paging: Partial<Pick<LogsQuery, "page" | "limit" | "search" | "sort">>,
  ) => void;
  /** Provider display names by ID; unknown IDs show as they are. */
  providerNames: Map<string, string>;
}) {
  const { page, limit, search, sort } = paging;
  const sorting: SortingState =
    sort === "recent"
      ? []
      : [{ id: sort.split(":")[0], desc: sort.endsWith(":desc") }];
  const columns = useMemo<ColumnDef<typeof features, Log>[]>(
    () => [
      {
        id: "indicator",
        header: () => <span className="sr-only">Status indicator</span>,
        enableSorting: false,
        cell: ({ row }) => (
          <span
            aria-hidden="true"
            className={`block h-6 w-1 rounded-sm ${statusColor(row.original.status)}`}
          />
        ),
      },
      {
        accessorKey: "created_at",
        header: "Time",
        cell: ({ row }) => (
          <button
            type="button"
            data-log-open
            aria-label={`View request ${row.original.id}`}
            aria-haspopup="dialog"
            className="flex flex-col rounded-sm text-left leading-tight focus-visible:outline-2 focus-visible:outline-ring"
            onClick={(event) => onSelect(row.original.id, event.currentTarget)}
          >
            <span className="text-xs tabular-nums">
              {formatTimestamp(row.original.created_at)}
            </span>
            <span className="text-[11px] text-muted-foreground">
              {relativeDate(row.original.created_at)}
            </span>
          </button>
        ),
      },
      {
        accessorKey: "model",
        header: "Provider / model",
        cell: ({ row }) => (
          <>
            <div className="font-medium">{row.original.model}</div>
            <div className="text-xs text-muted-foreground">
              {providerNames.get(row.original.provider) ??
                row.original.provider}
            </div>
          </>
        ),
      },
      {
        accessorKey: "path",
        header: "Type",
        cell: ({ row }) => (
          <span
            title={row.original.path}
            className="inline-flex max-w-48 truncate rounded-sm bg-muted px-1.5 py-1 font-mono text-[11px] font-medium uppercase"
          >
            {requestType(row.original)}
          </span>
        ),
      },
      {
        accessorKey: "status",
        header: "Status",
        cell: ({ row }) => (
          <span
            className={`rounded-md px-2 py-1 text-xs font-medium ${row.original.status >= 400 ? "bg-destructive/10 text-destructive" : "bg-muted text-foreground"}`}
          >
            {row.original.status}
          </span>
        ),
      },
      {
        accessorKey: "latency_ms",
        header: "Latency",
        cell: ({ row }) => `${number.format(row.original.latency_ms)} ms`,
      },
      {
        id: "tokens",
        header: "Tokens",
        enableSorting: false,
        cell: ({ row }) => (
          <span className="text-xs tabular-nums">
            {tokenCount(row.original)}
          </span>
        ),
      },
    ],
    [onSelect, providerNames],
  );
  const table = useTable({
    features,
    data: logs,
    columns,
    state: { sorting },
    manualSorting: true,
    manualFiltering: true,
    manualPagination: true,
    onSortingChange: (updater) => {
      const next = typeof updater === "function" ? updater(sorting) : updater;
      onPagingChange({
        sort: next.length
          ? (`${next[0].id}:${next[0].desc ? "desc" : "asc"}` as LogsSort)
          : "recent",
        page: 1,
      });
    },
  });
  const rows = table.getRowModel().rows;
  const pageCount = Math.ceil(total / limit);

  return (
    <Card aria-labelledby="logs-heading" className="min-w-0 py-0">
      <div className="flex flex-wrap items-end justify-between gap-4 border-b p-5">
        <div>
          <h2 id="logs-heading" className="text-lg font-semibold">
            Request logs
          </h2>
          <p className="mt-1 text-sm text-muted-foreground">
            Select a request to inspect its details.
          </p>
        </div>
        <div className="relative w-full sm:w-72">
          <Search
            aria-hidden="true"
            className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground"
          />
          <Input
            type="search"
            aria-label="Search request logs"
            value={search}
            onChange={(event) =>
              onPagingChange({ search: event.target.value, page: 1 })
            }
            placeholder="Search logs…"
            className="h-9 w-full rounded-lg border border-input bg-background pr-3 pl-9 text-sm outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50"
          />
        </div>
      </div>
      <div className="px-5 pt-4 sm:hidden">
        <div className="flex items-center gap-3 text-sm">
          <label htmlFor="logs-sort">Sort by</label>
          <Select
            items={sortOptions}
            value={sort}
            onValueChange={(value) => {
              if (value) onPagingChange({ sort: value as LogsSort, page: 1 });
            }}
          >
            <SelectTrigger id="logs-sort" className="min-w-0">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {sortOptions.map(({ value, label }) => (
                <SelectItem key={value} value={value}>
                  {label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      </div>
      <div className="sm:hidden">
        {rows.map((row) => {
          const log = row.original;
          return (
            <article
              key={row.id}
              className="relative min-w-0 border-b p-4 pl-6 last:border-0"
            >
              <span
                aria-hidden="true"
                className={`absolute top-4 bottom-4 left-3 w-1 rounded-sm ${statusColor(log.status)}`}
              />
              <div className="flex min-w-0 items-start justify-between gap-3">
                <div className="min-w-0">
                  <p className="font-medium break-all">{log.model}</p>
                  <p className="text-xs break-all text-muted-foreground">
                    {providerNames.get(log.provider) ?? log.provider}
                  </p>
                </div>
                <Button
                  variant="outline"
                  size="sm"
                  aria-label={`View request ${log.id}`}
                  aria-haspopup="dialog"
                  onClick={(event) => onSelect(log.id, event.currentTarget)}
                >
                  View
                </Button>
              </div>
              <p
                title={log.path}
                className="mt-3 inline-block max-w-full rounded-sm bg-muted px-1.5 py-1 text-[11px] font-medium break-all uppercase"
              >
                {requestType(log)}
              </p>
              <div className="mt-3 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs">
                <span className="text-muted-foreground">
                  {formatTimestamp(log.created_at)}
                  <span className="block text-[11px]">
                    {relativeDate(log.created_at)}
                  </span>
                </span>
                <span
                  className={`rounded-md px-2 py-1 font-medium ${log.status >= 400 ? "bg-destructive/10 text-destructive" : "bg-muted text-foreground"}`}
                >
                  {log.status}
                </span>
                <span>{number.format(log.latency_ms)} ms</span>
                <span>{tokenCount(log)}</span>
              </div>
            </article>
          );
        })}
      </div>
      <div className="hidden min-w-0 overflow-x-auto sm:block">
        <Table className="w-full min-w-212.5 text-left text-sm">
          <TableHeader className="border-b text-xs text-muted-foreground">
            {table.getHeaderGroups().map((group) => (
              <TableRow key={group.id}>
                {group.headers.map((header) => {
                  const sorted = header.column.getIsSorted();
                  return (
                    <TableHead
                      key={header.id}
                      className="px-5 py-3 font-medium"
                      scope="col"
                      aria-sort={
                        sorted === "asc"
                          ? "ascending"
                          : sorted === "desc"
                            ? "descending"
                            : undefined
                      }
                    >
                      {header.column.getCanSort() ? (
                        <Button
                          variant="ghost"
                          size="sm"
                          className="-ml-3"
                          onClick={header.column.getToggleSortingHandler()}
                        >
                          {flexRender(
                            header.column.columnDef.header,
                            header.getContext(),
                          )}
                          <ArrowUpDown aria-hidden="true" className="size-4" />
                        </Button>
                      ) : (
                        flexRender(
                          header.column.columnDef.header,
                          header.getContext(),
                        )
                      )}
                    </TableHead>
                  );
                })}
              </TableRow>
            ))}
          </TableHeader>
          <TableBody>
            {rows.map((row) => (
              <TableRow
                key={row.id}
                className="cursor-pointer border-b last:border-0 hover:bg-muted/50"
                onClick={(event) => {
                  if ((event.target as HTMLElement).closest("button")) return;
                  const trigger =
                    event.currentTarget.querySelector<HTMLButtonElement>(
                      "[data-log-open]",
                    );
                  if (trigger) onSelect(row.original.id, trigger);
                }}
              >
                {row.getVisibleCells().map((cell) => (
                  <TableCell
                    key={cell.id}
                    className={
                      cell.column.id === "indicator"
                        ? "w-1 px-3 py-1.5"
                        : "px-4 py-1.5"
                    }
                  >
                    {flexRender(cell.column.columnDef.cell, cell.getContext())}
                  </TableCell>
                ))}
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </div>
      <div>
        {rows.length === 0 && (
          <p className="px-5 py-10 text-center text-sm text-muted-foreground">
            No requests match the current filters or search.
          </p>
        )}
      </div>
      {total > 0 && (
        <Pagination
          aria-label="Request log pages"
          className="flex flex-wrap items-center justify-between gap-3 border-t px-5 py-4"
        >
          <p aria-live="polite" className="text-sm text-muted-foreground">
            {number.format(Math.min((page - 1) * limit + 1, total))}–
            {number.format(Math.min(page * limit, total))} of{" "}
            {number.format(total)} requests
          </p>
          <div className="flex items-center gap-2 text-sm">
            <label htmlFor="logs-page-size">Rows per page</label>
            <Select
              items={pageSizeOptions(limit)}
              value={String(limit)}
              onValueChange={(value) => {
                if (value) onPagingChange({ limit: Number(value), page: 1 });
              }}
            >
              <SelectTrigger id="logs-page-size" size="sm">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {pageSizeOptions(limit).map(({ value, label }) => (
                  <SelectItem key={value} value={value}>
                    {label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <PaginationContent>
            <PaginationItem>
              <Button
                variant="ghost"
                size="sm"
                aria-label="Go to previous page"
                disabled={page <= 1}
                onClick={() => onPagingChange({ page: page - 1 })}
              >
                <ChevronLeft aria-hidden="true" /> Previous
              </Button>
            </PaginationItem>
            <PaginationItem>
              <span className="px-2 text-sm" aria-current="page">
                {page} / {pageCount}
              </span>
            </PaginationItem>
            <PaginationItem>
              <Button
                variant="ghost"
                size="sm"
                aria-label="Go to next page"
                disabled={page >= pageCount}
                onClick={() => onPagingChange({ page: page + 1 })}
              >
                Next <ChevronRight aria-hidden="true" />
              </Button>
            </PaginationItem>
          </PaginationContent>
        </Pagination>
      )}
    </Card>
  );
}
