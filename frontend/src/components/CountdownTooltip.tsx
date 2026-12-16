import { useEffect, useState } from "react";
import { formatCountdown } from "@/lib/date";
import { Tooltip, TooltipContent, TooltipTrigger } from "./ui/tooltip";

export function CountdownTooltip({
  target,
  prefix,
  expiredLabel,
  className,
}: {
  target: Date;
  prefix: string;
  expiredLabel: string;
  className?: string;
}) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);
  const minutes = Math.ceil((target.getTime() - now) / 60_000);
  return (
    <Tooltip>
      <TooltipTrigger
        className={`text-left whitespace-nowrap underline decoration-dotted underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2${className ? ` ${className}` : ""}`}
      >
        {minutes > 0 ? `${prefix} ${formatCountdown(minutes)}` : expiredLabel}
      </TooltipTrigger>
      <TooltipContent>{target.toLocaleString()}</TooltipContent>
    </Tooltip>
  );
}
