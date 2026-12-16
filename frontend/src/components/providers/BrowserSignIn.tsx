import { PollingSignInFrame } from "./PollingSignInFrame";
import type { SignInFlow } from "./signInFlow";
import { useSignInPolling } from "./useSignInPolling";

export function BrowserSignIn({
  providerId,
  flow,
  onFailure,
  onComplete,
  onCancel,
}: {
  providerId: string;
  flow: Extract<SignInFlow, { kind: "cursor" }>;
  onFailure: (error: string) => void;
  onComplete: () => void;
  onCancel: () => void;
}) {
  useSignInPolling({
    providerId,
    providerKind: "cursor",
    flow,
    onComplete,
    onFailure,
  });
  return (
    <PollingSignInFrame
      url={flow.data.url}
      linkLabel="Cursor authorization"
      instructionsSuffix="and sign in."
      onCancel={onCancel}
    />
  );
}
