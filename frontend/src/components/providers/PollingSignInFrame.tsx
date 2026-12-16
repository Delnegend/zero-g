import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";

export function PollingSignInFrame({
  url,
  linkLabel,
  instructionsSuffix,
  children,
  onCancel,
}: {
  url: string;
  linkLabel: string;
  instructionsSuffix: string;
  children?: ReactNode;
  onCancel: () => void;
}) {
  return (
    <div className="mt-4 grid gap-3 text-sm">
      <p>
        Open{" "}
        <a
          className="underline"
          href={url}
          target="_blank"
          rel="noopener noreferrer"
        >
          {linkLabel}
        </a>{" "}
        {instructionsSuffix}
      </p>
      {children}
      <p role="status" className="text-muted-foreground">
        Waiting for authorization…
      </p>
      <div>
        <Button variant="outline" onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </div>
  );
}
