import { CopyText } from "@/components/CopyText";
import { PollingSignInFrame } from "./PollingSignInFrame";
import type { SignInFlow } from "./signInFlow";
import { useSignInPolling } from "./useSignInPolling";

export function DeviceSignIn({
  providerId,
  providerKind,
  flow,
  onError,
  onFailure,
  onComplete,
  onCancel,
}: {
  providerId: string;
  providerKind: string;
  flow: Extract<SignInFlow, { kind: "device" }>;
  onError: (error: string) => void;
  onFailure: (error: string) => void;
  onComplete: () => void;
  onCancel: () => void;
}) {
  useSignInPolling({ providerId, providerKind, flow, onComplete, onFailure });
  return (
    <PollingSignInFrame
      url={flow.data.url}
      linkLabel="OpenAI device authorization"
      instructionsSuffix="and enter this code:"
      onCancel={onCancel}
    >
      <CopyText
        text={flow.data.user_code}
        label={`Copy device code ${flow.data.user_code}`}
        textClassName="text-lg font-semibold"
        onError={() => onError("Could not copy the device code.")}
      />
    </PollingSignInFrame>
  );
}
