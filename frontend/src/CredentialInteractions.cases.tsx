import { test } from "node:test";
import assert from "node:assert/strict";
import {
  act,
  within,
  waitFor,
  screen,
  userEvent,
  CredentialsCard,
  CredentialUsage,
  ProviderCard,
  ProvidersPage,
  TooltipProvider,
  mount,
} from "./interactionTestSetup";

const ALPHA_PROVIDER = {
  id: "alpha",
  name: "Alpha",
  kind: "openai",
  base_url: "https://example.test",
  keyless: false,
} as const;

const OLLAMA_PROVIDER = {
  id: "ollama",
  name: "Ollama",
  kind: "openai",
  base_url: "http://localhost:11434/v1",
  keyless: true,
} as const;

const OPENAI_KIND = {
  value: "openai",
  label: "OpenAI-compatible",
  api_key: true,
  usage_refreshable: true,
  oauth: false,
  fixed_id: null,
  fixed_name: null,
} as const;

const AGY_PROVIDER = {
  id: "agy",
  name: "Google Antigravity",
  kind: "agy",
  base_url: "",
  keyless: false,
} as const;

const AGY_KIND = {
  value: "agy",
  label: "Google Antigravity",
  api_key: false,
  usage_refreshable: false,
  oauth: false,
  fixed_id: "agy",
  fixed_name: "Google Antigravity",
} as const;

function mountProviderCard(
  provider: Parameters<typeof ProviderCard>[0]["provider"],
  kind: Parameters<typeof ProviderCard>[0]["kind"],
  onDelete: () => void = () => {},
) {
  return mount(
    <TooltipProvider>
      <ProviderCard
        provider={provider}
        kind={kind}
        onEdit={() => {}}
        onDelete={onDelete}
        deleting={false}
      />
    </TooltipProvider>,
  );
}

test("adding a credential saves it and shows it in the list", async () => {
  let credential:
    | {
        id: string;
        name: string;
        weight: number;
        enabled: boolean;
        connected: boolean;
      }
    | undefined;
  globalThis.fetch = (async (_url, options) => {
    if (options?.method === "POST") {
      const body = JSON.parse(String(options.body));
      credential = { id: "one", ...body, connected: false };
      return Response.json(credential);
    }
    return Response.json({ credentials: credential ? [credential] : [] });
  }) as typeof fetch;
  const user = userEvent.setup();
  mountProviderCard(ALPHA_PROVIDER, OPENAI_KIND);
  await user.click(screen.getByRole("button", { name: "Add credential" }));
  const dialog = await screen.findByRole("dialog", { name: "Add credential" });
  await user.type(within(dialog).getByLabelText("Name"), "Production");
  await user.click(
    within(dialog).getByRole("button", { name: "Save credential" }),
  );
  await screen.findByText("Production");
  assert.equal(screen.queryByRole("dialog"), null);
});

test("Antigravity credentials ask only for a name and save the defaults", async () => {
  const bodies: unknown[] = [];
  globalThis.fetch = (async (_url, options) => {
    if (options?.method === "POST") {
      const body = JSON.parse(String(options.body));
      bodies.push(body);
      return Response.json({ id: "one", ...body, connected: false });
    }
    return Response.json({ credentials: [] });
  }) as typeof fetch;
  const user = userEvent.setup();
  mountProviderCard(AGY_PROVIDER, AGY_KIND);
  await user.click(screen.getByRole("button", { name: "Add credential" }));
  const dialog = await screen.findByRole("dialog", { name: "Add credential" });
  assert.equal(within(dialog).queryByLabelText("Weight"), null);
  assert.equal(within(dialog).queryByText("Enabled"), null);
  await user.type(within(dialog).getByLabelText("Name"), "Personal");
  await user.click(
    within(dialog).getByRole("button", { name: "Save credential" }),
  );
  await waitFor(() => assert.equal(bodies.length, 1));
  assert.deepEqual(bodies[0], { name: "Personal", weight: 1, enabled: true });
});

test("keyless provider hides credentials and add button on provider card", async () => {
  globalThis.fetch = (async () =>
    Response.json({ credentials: [] })) as typeof fetch;
  mountProviderCard(OLLAMA_PROVIDER, OPENAI_KIND);
  assert.ok(screen.getByRole("heading", { name: "Ollama" }));
  assert.ok(screen.getByText(/Keyless/));
  assert.equal(screen.queryByRole("button", { name: "Add credential" }), null);
  assert.equal(screen.queryByText("Credentials"), null);
});

test("keyless provider allows immediate deletion even if credentials exist", async () => {
  globalThis.fetch = (async () =>
    Response.json({
      credentials: [
        {
          id: "one",
          name: "Leftover",
          weight: 1,
          enabled: true,
          connected: true,
        },
      ],
    })) as typeof fetch;
  mountProviderCard(OLLAMA_PROVIDER, OPENAI_KIND);
  const deleteButton = screen.getByRole("button", { name: "Delete Ollama" });
  await waitFor(() =>
    assert.equal((deleteButton as HTMLButtonElement).disabled, false),
  );
});

test("credential editing retains a blank API key unless keyless is selected", async () => {
  const requests: unknown[] = [];
  let secret = "existing-secret";
  let credential = {
    id: "credential-1",
    name: "Production",
    weight: 1,
    enabled: true,
    connected: true,
  };
  globalThis.fetch = (async (url, options) => {
    const path = String(url);
    if (
      path === "/api/providers/alpha/credentials" &&
      options?.method === "GET"
    ) {
      return Response.json({ credentials: [credential] });
    }
    if (
      path === "/api/providers/alpha/credentials/credential-1" &&
      options?.method === "PUT"
    ) {
      const body = JSON.parse(String(options.body));
      requests.push(body);
      if ("api_key" in body) secret = body.api_key;
      credential = {
        ...credential,
        name: body.name,
        weight: body.weight,
        enabled: body.enabled,
        connected: secret.length > 0,
      };
      return Response.json(credential);
    }
    throw new Error(`Unexpected request: ${path}`);
  }) as typeof fetch;
  const user = userEvent.setup();
  mount(
    <CredentialsCard
      provider={ALPHA_PROVIDER}
      kind={{ ...OPENAI_KIND, label: "OpenAI" }}
      onLogin={() => {}}
      loginBusy={false}
    />,
  );
  await screen.findByText(/Weight: 1.*Enabled.*Connected/);
  await user.click(screen.getByRole("button", { name: "Edit Production" }));
  let dialog = await screen.findByRole("dialog");
  await user.clear(within(dialog).getByLabelText("Name"));
  await user.type(within(dialog).getByLabelText("Name"), "Renamed");
  await user.click(
    within(dialog).getByRole("button", { name: "Save credential" }),
  );
  await waitFor(() => assert.equal(screen.queryByRole("dialog"), null));
  assert.deepEqual(requests[0], { name: "Renamed", weight: 1, enabled: true });
  await screen.findByText("Renamed");
  await screen.findByText(/Weight: 1.*Enabled.*Connected/);
  await user.click(screen.getByRole("button", { name: "Edit Renamed" }));
  dialog = await screen.findByRole("dialog");
  await user.type(within(dialog).getByLabelText(/^API key/), "new-secret");
  await user.click(
    within(dialog).getByRole("button", { name: "Save credential" }),
  );
  await screen.findByText(/Weight: 1.*Enabled.*Connected/);
  assert.deepEqual(requests[1], {
    name: "Renamed",
    weight: 1,
    enabled: true,
    api_key: "new-secret",
  });
  await user.click(screen.getByRole("button", { name: "Delete Renamed" }));
  assert.ok(await screen.findByRole("dialog", { name: "Delete credential?" }));
  await user.click(screen.getByRole("button", { name: "Cancel" }));
});

test("provider deletion stays unavailable until all credentials are removed", async () => {
  let present = true;
  let release!: (response: Response) => void;
  let loads = 0;
  globalThis.fetch = (async (_url, options) => {
    if (options?.method === "DELETE") {
      present = false;
      return new Response(null, { status: 204 });
    }
    loads++;
    const value = {
      credentials: present
        ? [
            {
              id: "one",
              name: "Disabled",
              weight: 1,
              enabled: false,
              connected: false,
            },
          ]
        : [],
    };
    if (loads === 1)
      return new Promise<Response>((resolve) => {
        release = resolve;
      });
    return Response.json(value);
  }) as typeof fetch;
  let deleted = false;
  const user = userEvent.setup();
  mountProviderCard(ALPHA_PROVIDER, { ...OPENAI_KIND, label: "OpenAI" }, () => {
    deleted = true;
  });
  const deleteProvider = screen.getByRole("button", {
    name: "Delete Alpha",
  }) as HTMLButtonElement;
  assert.equal(deleteProvider.disabled, true);
  await waitFor(() => assert.equal(loads, 1));
  release(
    Response.json({
      credentials: [
        {
          id: "one",
          name: "Disabled",
          weight: 1,
          enabled: false,
          connected: false,
        },
      ],
    }),
  );
  await screen.findByText("Disabled");
  await user.hover(screen.getByLabelText("Why Alpha cannot be deleted"));
  assert.ok(
    await screen.findByText(
      "Remove all credentials before deleting this provider.",
    ),
  );
  assert.equal(deleteProvider.disabled, true);
  await user.click(screen.getByRole("button", { name: "Delete Disabled" }));
  await user.click(
    within(await screen.findByRole("dialog")).getByRole("button", {
      name: "Delete credential",
    }),
  );
  await waitFor(() => assert.equal(deleteProvider.disabled, false));
  await user.click(deleteProvider);
  assert.equal(deleted, true);
});

test("provider deletion remains disabled when credentials cannot be loaded", async () => {
  globalThis.fetch = (async () =>
    new Response("Credentials unavailable", { status: 503 })) as typeof fetch;
  mount(
    <ProviderCard
      provider={{
        id: "alpha",
        name: "Alpha",
        kind: "openai",
        base_url: "https://example.test",
        keyless: false,
      }}
      onEdit={() => {}}
      onDelete={() => {}}
      deleting={false}
    />,
  );
  assert.ok(await screen.findByText("Credentials unavailable"));
  assert.equal(
    (screen.getByRole("button", { name: "Delete Alpha" }) as HTMLButtonElement)
      .disabled,
    true,
  );
});

test("provider deletion reports a conflict if credentials were added elsewhere", async () => {
  globalThis.fetch = (async (url, options) => {
    const path = String(url);
    if (path === "/api/providers" && options?.method === "GET")
      return Response.json({
        providers: [
          {
            id: "alpha",
            name: "Alpha",
            kind: "openai",
            base_url: "https://example.test",
            keyless: false,
          },
        ],
      });
    if (path === "/api/provider-kinds")
      return Response.json({
        kinds: [
          {
            value: "openai",
            label: "OpenAI",
            api_key: true,
            usage_refreshable: true,
            oauth: false,
            fixed_id: null,
            fixed_name: null,
          },
        ],
      });
    if (path.endsWith("/credentials"))
      return Response.json({ credentials: [] });
    if (path === "/api/providers/alpha" && options?.method === "DELETE")
      return new Response(
        "Remove all credentials before deleting this provider",
        { status: 409 },
      );
    throw new Error(`Unexpected request: ${path}`);
  }) as typeof fetch;
  const user = userEvent.setup();
  mount(<ProvidersPage />);
  const button = await screen.findByRole("button", { name: "Delete Alpha" });
  await waitFor(() =>
    assert.equal((button as HTMLButtonElement).disabled, false),
  );
  await user.click(button);
  await user.click(
    within(await screen.findByRole("dialog")).getByRole("button", {
      name: "Delete provider",
    }),
  );
  assert.ok(
    await screen.findByText(
      "Remove all credentials before deleting this provider",
    ),
  );
  assert.ok(screen.getByRole("dialog"));
});

test("credential names show available account emails and plans without placeholders", async () => {
  globalThis.fetch = (async (url) =>
    String(url).endsWith("/usage")
      ? Response.json({ kind: "grouped_quota", groups: [] })
      : Response.json({
          credentials: [
            {
              id: "one",
              name: "Personal",
              email: "person@example.test",
              plan_type: "pro",
              weight: 1,
              enabled: true,
              connected: true,
            },
            {
              id: "two",
              name: "Work",
              weight: 1,
              enabled: true,
              connected: false,
            },
            {
              id: "three",
              name: "Anonymous",
              plan_type: "plus",
              weight: 1,
              enabled: true,
              connected: false,
            },
          ],
        })) as typeof fetch;
  mount(
    <CredentialsCard
      provider={{
        id: "codex",
        name: "OpenAI Codex",
        kind: "codex",
        base_url: "",
        keyless: false,
      }}
      kind={{
        value: "codex",
        label: "Codex",
        fixed_id: "codex",
        fixed_name: "OpenAI Codex",
        oauth: true,
        api_key: false,
        usage_refreshable: true,
      }}
      onLogin={() => {}}
      loginBusy={false}
    />,
  );
  assert.ok(await screen.findByText("person@example.test", { exact: false }));
  assert.ok(screen.getByText("pro", { exact: true }));
  assert.ok(screen.getByText("plus", { exact: true }));
  assert.ok(screen.getByText("Work", { exact: true }));
  assert.equal(screen.queryByText(/Work •/), null);
});

test("OpenRouter credentials configure and remove a management key and show balance", async () => {
  const requests: { url: string; method: string; body: unknown }[] = [];
  globalThis.fetch = (async (url, options) => {
    const path = String(url);
    const method = options?.method ?? "GET";
    if (method === "PUT" || method === "DELETE") {
      requests.push({
        url: path,
        method,
        body: options?.body ? JSON.parse(String(options.body)) : undefined,
      });
      if (method === "PUT" && requests.length === 1) {
        return new Response(null, { status: 500 });
      }
      return new Response(null, { status: 204 });
    }
    if (path.endsWith("/usage")) {
      return Response.json({ kind: "balance", amount: 12.5, currency: "USD" });
    }
    return Response.json({
      credentials: [
        {
          id: "account",
          name: "Account",
          weight: 1,
          enabled: true,
          connected: true,
        },
      ],
    });
  }) as typeof fetch;
  const user = userEvent.setup();
  mount(
    <CredentialsCard
      provider={{
        id: "openrouter",
        name: "OpenRouter",
        kind: "openrouter",
        base_url: "https://openrouter.ai/api/v1",
        keyless: false,
      }}
      kind={{
        value: "openrouter",
        label: "OpenRouter",
        api_key: true,
        usage_refreshable: true,
        oauth: false,
        fixed_id: "openrouter",
        fixed_name: "OpenRouter",
      }}
      onLogin={() => {}}
      loginBusy={false}
    />,
  );
  assert.ok(await screen.findByText("$12.50"));
  assert.equal(
    screen.getByRole("button", { name: "Configure management key" })
      .parentElement,
    screen.getByRole("button", { name: "Delete Account" }).parentElement,
  );
  await user.click(
    screen.getByRole("button", { name: "Configure management key" }),
  );
  await user.type(
    screen.getByLabelText("Management key"),
    "test-management-key",
  );
  await user.click(screen.getByRole("button", { name: "Save" }));
  assert.ok(
    await screen.findByText("Could not save the management key. Try again."),
  );
  assert.equal(
    (
      screen.getByRole("button", {
        name: "Save",
      }) as HTMLButtonElement
    ).disabled,
    false,
  );
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => assert.equal(requests.length, 2));
  assert.deepEqual(requests[1], {
    url: "/api/providers/openrouter/credentials/account/openrouter/management-key",
    method: "PUT",
    body: { management_key: "test-management-key" },
  });
  await waitFor(() => assert.equal(screen.queryByRole("dialog"), null));
  await user.click(
    screen.getByRole("button", { name: "Configure management key" }),
  );
  await user.click(screen.getByRole("button", { name: "Remove" }));
  await waitFor(() => assert.equal(requests.length, 3));
  assert.deepEqual(requests[2], {
    url: "/api/providers/openrouter/credentials/account/openrouter/management-key",
    method: "DELETE",
    body: undefined,
  });
});

test("Zen console configuration sits with credential actions and can be saved", async () => {
  let saved = false;
  globalThis.fetch = (async (url, options) => {
    const path = String(url);
    if (path.endsWith("/console") && options?.method === "PUT") {
      saved = true;
      return new Response(null, { status: 204 });
    }
    if (path.endsWith("/usage"))
      return Response.json({ kind: "balance", amount: 10, currency: "USD" });
    return Response.json({
      credentials: [
        {
          id: "account",
          name: "Account",
          weight: 1,
          enabled: true,
          connected: true,
        },
      ],
    });
  }) as typeof fetch;
  const user = userEvent.setup();
  mount(
    <CredentialsCard
      provider={{
        id: "zen",
        name: "OpenCode Zen",
        kind: "zen",
        base_url: "",
        keyless: false,
      }}
      kind={{
        value: "zen",
        label: "Zen",
        api_key: true,
        usage_refreshable: true,
        oauth: false,
        fixed_id: "zen",
        fixed_name: "OpenCode Zen",
      }}
      onLogin={() => {}}
      loginBusy={false}
    />,
  );
  const configure = await screen.findByRole("button", {
    name: "Configure console",
  });
  assert.equal(
    configure.parentElement,
    screen.getByRole("button", { name: "Delete Account" }).parentElement,
  );
  const refresh = await screen.findByRole("button", {
    name: "Refresh usage",
  });
  assert.equal(
    refresh.parentElement,
    screen.getByRole("button", { name: "Delete Account" }).parentElement,
  );
  await user.click(configure);
  await user.type(screen.getByLabelText("Workspace ID"), "workspace");
  await user.type(screen.getByLabelText("Console session"), "test-session");
  await user.click(screen.getByRole("button", { name: "Save session" }));
  await waitFor(() => assert.equal(saved, true));
  await waitFor(() => assert.equal(screen.queryByRole("dialog"), null));
});

test("Antigravity cards show when the quota was last reported and have no refresh button", async () => {
  const now = Math.floor(Date.now() / 1000);
  globalThis.fetch = (async (url) => {
    const path = String(url);
    if (path.endsWith("/credentials"))
      return Response.json({
        credentials: [
          {
            id: "one",
            name: "Reported",
            weight: 1,
            enabled: true,
            connected: true,
            updated_at: now - 5 * 60,
          },
          {
            id: "two",
            name: "Waiting",
            weight: 1,
            enabled: true,
            connected: false,
          },
        ],
      });
    if (path.endsWith("/usage"))
      return Response.json({ kind: "grouped_quota", groups: [] });
    throw new Error(`Unexpected request: ${path}`);
  }) as typeof fetch;
  mount(
    <CredentialsCard
      provider={AGY_PROVIDER}
      kind={AGY_KIND}
      onLogin={() => {}}
      loginBusy={false}
    />,
  );
  await screen.findByText("Last updated 5 minutes ago");
  await screen.findByText("No report received yet");
  assert.equal(screen.queryByText(/Weight:/), null);
  assert.equal(screen.queryByRole("button", { name: /Refresh usage/ }), null);
});

test("Claude cards keep their weight line and add when usage was last read, with no refresh button", async () => {
  const now = Math.floor(Date.now() / 1000);
  globalThis.fetch = (async (url) => {
    const path = String(url);
    if (path.endsWith("/credentials"))
      return Response.json({
        credentials: [
          {
            id: "one",
            name: "Seen",
            weight: 1,
            enabled: true,
            connected: true,
            updated_at: now - 5 * 60,
          },
          {
            id: "two",
            name: "Quiet",
            weight: 2,
            enabled: true,
            connected: true,
          },
        ],
      });
    if (path.endsWith("/usage"))
      return Response.json({ kind: "grouped_quota", groups: [] });
    if (path.endsWith("/resets")) return Response.json({ credits: [] });
    throw new Error(`Unexpected request: ${path}`);
  }) as typeof fetch;
  mount(
    <CredentialsCard
      provider={{
        id: "claude",
        name: "Claude Code",
        kind: "claude",
        base_url: "",
        keyless: false,
      }}
      kind={{
        value: "claude",
        label: null,
        api_key: false,
        usage_refreshable: false,
        oauth: true,
        fixed_id: "claude",
        fixed_name: "Claude Code",
      }}
      onLogin={() => {}}
      loginBusy={false}
    />,
  );
  await screen.findByText(
    "Weight: 1 · Enabled · Connected · Last updated 5 minutes ago",
  );
  assert.ok(screen.getByText("Weight: 2 · Enabled · Connected"));
  assert.equal(screen.queryByRole("button", { name: /Refresh usage/ }), null);
});

test("quota resets show a countdown and reveal the exact time", async () => {
  const reset = Math.floor(Date.now() / 1000) + 2 * 3600 + 45;
  globalThis.fetch = (async () =>
    Response.json({
      kind: "quota",
      windows: [
        { label: "5 hours", remaining_percent: null, reset_at: reset },
        { label: "Weekly", remaining_percent: null, reset_at: reset - 86400 },
      ],
    })) as typeof fetch;
  const user = userEvent.setup();
  mount(
    <TooltipProvider>
      <CredentialUsage
        providerId="codex"
        providerKind="codex"
        credentialId="account"
        credentialName="Account"
        connected
      />
    </TooltipProvider>,
  );
  const trigger = await screen.findByRole("button", {
    name: "Resets in 2h 1m",
  });
  assert.ok(screen.getByRole("button", { name: "Reset due" }));
  await user.hover(trigger);
  assert.ok(await screen.findByText(new Date(reset * 1000).toLocaleString()));
});

for (const kind of ["claude", "agy"]) {
  test(`${kind} quotas show each pool with its own windows`, async () => {
    globalThis.fetch = (async () =>
      Response.json({
        kind: "grouped_quota",
        groups: [
          {
            label: "Gemini Models",
            windows: [
              { label: "5 hours", remaining_percent: 80, reset_at: null },
              { label: "Weekly", remaining_percent: 40, reset_at: null },
            ],
          },
          {
            label: "Claude and GPT models",
            windows: [
              { label: "5 hours", remaining_percent: 30, reset_at: null },
              { label: "Weekly", remaining_percent: null, reset_at: null },
              { label: "Daily", remaining_percent: 0, reset_at: null },
              { label: "Monthly", remaining_percent: 100, reset_at: null },
            ],
          },
        ],
      })) as typeof fetch;
    mount(
      <CredentialUsage
        providerId={kind}
        providerKind={kind}
        credentialId="account"
        credentialName="Account"
        connected
      />,
    );
    const gemini = await screen.findByRole("group", { name: "Gemini Models" });
    const claude = screen.getByRole("group", { name: "Claude and GPT models" });
    assert.ok(within(gemini).getByText("80% left"));
    assert.ok(within(gemini).getByText("40% left"));
    assert.ok(within(claude).getByText("30% left"));
    assert.ok(within(claude).getByText("Unknown left"));
    assert.equal(
      within(gemini)
        .getByRole("progressbar", { name: "5 hours remaining" })
        .getAttribute("aria-valuenow"),
      "80",
    );
    assert.equal(
      within(gemini)
        .getByRole("progressbar", { name: "Weekly remaining" })
        .getAttribute("aria-valuenow"),
      "40",
    );
    assert.equal(
      within(claude).queryByRole("progressbar", { name: "Weekly remaining" }),
      null,
    );
    assert.equal(
      within(claude)
        .getByRole("progressbar", { name: "Daily remaining" })
        .getAttribute("aria-valuenow"),
      "0",
    );
    assert.equal(
      within(claude)
        .getByRole("progressbar", { name: "Monthly remaining" })
        .getAttribute("aria-valuenow"),
      "100",
    );
  });
}

test("connected Claude credentials show subscription quota", async () => {
  globalThis.fetch = (async (url) =>
    String(url).endsWith("/usage")
      ? Response.json({
          kind: "grouped_quota",
          groups: [
            {
              label: "Claude subscription",
              windows: [
                { label: "5 hours", remaining_percent: 80, reset_at: null },
                { label: "Weekly", remaining_percent: 60, reset_at: null },
              ],
            },
          ],
        })
      : Response.json({
          credentials: [
            {
              id: "account",
              name: "Account",
              weight: 1,
              enabled: true,
              connected: true,
            },
          ],
        })) as typeof fetch;
  mount(
    <CredentialsCard
      provider={{
        id: "claude",
        name: "Claude Code",
        kind: "claude",
        base_url: "",
        keyless: false,
      }}
      kind={{
        value: "claude",
        label: "Claude Code",
        api_key: false,
        usage_refreshable: true,
        oauth: true,
        fixed_id: "claude",
        fixed_name: "Claude Code",
      }}
      onLogin={() => {}}
      loginBusy={false}
    />,
  );
  const group = await screen.findByRole("group", {
    name: "Claude subscription",
  });
  assert.ok(within(group).getByText("80% left"));
  assert.ok(within(group).getByText("60% left"));
});

test("Codex device code copies with temporary confirmation", async () => {
  globalThis.fetch = (async (url) => {
    const path = String(url);
    if (path.endsWith("/credentials")) {
      return Response.json({
        credentials: [
          {
            id: "one",
            name: "Account",
            weight: 1,
            enabled: true,
            connected: false,
          },
        ],
      });
    }
    if (path.endsWith("/codex/start")) {
      return Response.json({
        id: "flow",
        url: "https://auth.openai.com/device",
        user_code: "ABCD-1234",
        interval: 60,
      });
    }
    throw new Error(`Unexpected request: ${path}`);
  }) as typeof fetch;
  const user = userEvent.setup();
  mount(
    <TooltipProvider>
      <ProviderCard
        provider={{
          id: "codex",
          name: "Codex",
          kind: "codex",
          base_url: "",
          keyless: false,
        }}
        kind={{
          value: "codex",
          label: "Codex",
          api_key: false,
          usage_refreshable: true,
          oauth: true,
          fixed_id: "codex",
          fixed_name: "Codex",
        }}
        onEdit={() => {}}
        onDelete={() => {}}
        deleting={false}
      />
    </TooltipProvider>,
  );
  await user.click(
    await screen.findByRole("button", { name: "Sign in Codex" }),
  );
  const button = await screen.findByRole("button", {
    name: "Copy device code ABCD-1234",
  });
  await user.hover(button);
  assert.ok(await screen.findByText("Click to copy", { exact: true }));
  await user.click(button);
  assert.equal(await navigator.clipboard.readText(), "ABCD-1234");
  assert.ok(screen.getByText("Copied", { exact: true }));
  assert.ok(await screen.findByText("Copied!", { exact: true }));
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 1100));
  });
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 200));
  });
  assert.equal(screen.queryByText("Copied", { exact: true }), null);
});

for (const [kind, label, host] of [
  ["claude", "Claude Code", "claude.ai"],
  ["cursor", "Cursor", "cursor.com"],
] as const) {
  test(`${label} sign-in uses its credential-scoped flow`, async () => {
    const requests: Array<{ path: string; body: unknown }> = [];
    const prefix = `/api/providers/alpha/credentials/credential-1/${kind}`;
    globalThis.fetch = (async (url, options) => {
      const path = String(url);
      if (path === "/api/providers/alpha/credentials")
        return Response.json({
          credentials: [
            {
              id: "credential-1",
              name: "Account",
              weight: 1,
              enabled: true,
              connected: false,
            },
          ],
        });
      requests.push({
        path,
        body: options?.body ? JSON.parse(String(options.body)) : null,
      });
      if (path === `${prefix}/start`)
        return Response.json({
          id: "flow-1",
          url: `https://${host}/authorize`,
          interval: 1,
          user_code: "ABCD",
        });
      if (path === `${prefix}/poll` || path === `${prefix}/finish`)
        return Response.json({ status: "complete" });
      throw new Error(`Unexpected request: ${path}`);
    }) as typeof fetch;
    const user = userEvent.setup();
    mount(
      <TooltipProvider>
        <ProviderCard
          provider={{
            id: "alpha",
            name: "Alpha",
            kind,
            base_url: "",
            keyless: false,
          }}
          kind={{
            value: kind,
            label,
            api_key: false,
            usage_refreshable: true,
            oauth: true,
            fixed_id: null,
            fixed_name: null,
          }}
          onEdit={() => {}}
          onDelete={() => {}}
          deleting={false}
        />
      </TooltipProvider>,
    );
    await user.click(
      await screen.findByRole("button", { name: `Sign in ${label}` }),
    );
    const link = await screen.findByRole("link", { name: /authorization/ });
    assert.equal(new URL(link.getAttribute("href")!).hostname, host);
    assert.equal(screen.queryByText(/quota/i), null);
    if (kind === "claude") {
      await user.type(
        screen.getByLabelText("Authorization code or callback URL"),
        "secret-code",
      );
      await user.click(
        screen.getByRole("button", { name: "Finish Claude sign-in" }),
      );
      await screen.findByText("Sign-in complete.");
      assert.deepEqual(requests[1], {
        path: `${prefix}/finish`,
        body: { id: "flow-1", code: "secret-code" },
      });
    } else {
      await screen.findByText("Sign-in complete.", {}, { timeout: 3000 });
      assert.deepEqual(requests[1], {
        path: `${prefix}/poll`,
        body: { id: "flow-1" },
      });
    }
  });
}

test("rejects an untrusted provider authorization URL", async () => {
  globalThis.fetch = (async (url) =>
    String(url).endsWith("/credentials")
      ? Response.json({
          credentials: [
            {
              id: "credential-1",
              name: "Account",
              weight: 1,
              enabled: true,
              connected: false,
            },
          ],
        })
      : Response.json({
          id: "flow-1",
          url: "https://evil.example/authorize",
          interval: 1,
        })) as typeof fetch;
  const user = userEvent.setup();
  mount(
    <ProviderCard
      provider={{
        id: "alpha",
        name: "Alpha",
        kind: "cursor",
        base_url: "",
        keyless: false,
      }}
      kind={{
        value: "cursor",
        label: "Cursor",
        api_key: false,
        usage_refreshable: true,
        oauth: true,
        fixed_id: null,
        fixed_name: null,
      }}
      onEdit={() => {}}
      onDelete={() => {}}
      deleting={false}
    />,
  );
  await user.click(
    await screen.findByRole("button", { name: "Sign in Cursor" }),
  );
  await screen.findByText("Invalid Cursor authorization URL.");
  assert.equal(screen.queryByRole("link", { name: /authorization/ }), null);
});

/** Serves usage and resets for one credential, recording every request and spending resets on POST. */
function mockResets(options?: {
  note?: string | null;
  credits?: object[];
  spendIn?: string;
  redeem?: () => Response;
}) {
  const expiresAt = Math.floor(Date.now() / 1000) + 3 * 86400 + 2 * 3600 + 630;
  const calls: string[] = [];
  const spent = new Set<string>();
  const all = options?.credits ?? [
    {
      id: "fable-1",
      label: "Fable reset",
      remaining: 2,
      expires_at: expiresAt,
      usable: true,
      note: null,
    },
    {
      id: "weekly-1",
      label: "Weekly reset",
      remaining: 1,
      expires_at: null,
      usable: false,
      note: "Nothing to reset yet",
    },
  ];
  globalThis.fetch = (async (url, init) => {
    const path = String(url);
    calls.push(`${init?.method ?? "GET"} ${path}`);
    if (path.endsWith("/usage")) {
      return Response.json({ kind: "quota", windows: [] });
    }
    if (path.endsWith("/redeem")) {
      const response =
        options?.redeem?.() ??
        Response.json({ redeemed: true, message: "Reset applied." });
      if (response.ok) spent.add(path.split("/").at(-2)!);
      return response;
    }
    return Response.json({
      credits: all.filter(
        (credit) => !spent.has((credit as { id: string }).id),
      ),
      note: options?.note ?? null,
      spend_in: options?.spendIn ?? null,
    });
  }) as typeof fetch;
  return { calls, expiresAt };
}

function mountResets(kind = "claude") {
  return mount(
    <TooltipProvider>
      <CredentialUsage
        providerId={kind}
        providerKind={kind}
        credentialId="account"
        credentialName="Account"
        connected
      />
    </TooltipProvider>,
  );
}

test("limit resets list each reset with its expiry and disable the unusable ones", async () => {
  const { expiresAt } = mockResets();
  const user = userEvent.setup();
  mountResets("codex");
  const resets = await screen.findByRole("group", {
    name: "Resets for Account",
  });
  assert.ok(within(resets).getByText("Fable reset"));
  assert.ok(within(resets).getByText("· 2 left"));
  assert.ok(within(resets).getByText("Weekly reset"));
  assert.ok(within(resets).getByText(/No expiry date/));
  assert.ok(within(resets).getByText(/Nothing to reset yet/));
  const [usable, unusable] = within(resets).getAllByRole("button", {
    name: "Reset now",
  });
  assert.equal(usable.hasAttribute("disabled"), false);
  assert.equal(unusable.hasAttribute("disabled"), true);
  const expiry = within(resets).getByRole("button", {
    name: "Expires in 3d 2h 11m",
  });
  await user.hover(expiry);
  assert.ok(
    await screen.findByText(new Date(expiresAt * 1000).toLocaleString()),
  );
});

test("Claude resets are only announced: no button to spend them", async () => {
  const { calls } = mockResets({ spendIn: "Claude Code" });
  mountResets("claude");
  const resets = await screen.findByRole("group", {
    name: "Resets for Account",
  });
  assert.ok(within(resets).getByText(/Spend it in Claude Code/));
  assert.ok(within(resets).getByText("Fable reset"));
  assert.ok(within(resets).getByText(/Expires in/));
  assert.equal(screen.queryByRole("button", { name: "Reset now" }), null);
  assert.equal(
    calls.some((call) => call.startsWith("POST")),
    false,
  );
});

test("using a reset asks first, then spends it and drops it from the list", async () => {
  const { calls } = mockResets();
  const user = userEvent.setup();
  mountResets("codex");
  const resets = await screen.findByRole("group", {
    name: "Resets for Account",
  });
  await user.click(
    within(resets).getAllByRole("button", { name: "Reset now" })[0],
  );
  const dialog = await screen.findByRole("dialog", { name: "Use this reset?" });
  assert.ok(within(dialog).getByText(/cannot be undone/));
  assert.equal(
    calls.some((call) => call.startsWith("POST")),
    false,
    "nothing is spent before the user confirms",
  );
  await user.click(within(dialog).getByRole("button", { name: "Use reset" }));
  await waitFor(() =>
    assert.ok(
      calls.includes(
        "POST /api/providers/codex/credentials/account/resets/fable-1/redeem",
      ),
    ),
  );
  await waitFor(() => assert.equal(screen.queryByText("Fable reset"), null));
  assert.ok(screen.getByText("Weekly reset"));
  assert.equal(screen.queryByRole("dialog"), null);
  // The quota windows are read again, since the reset changed them.
  await waitFor(() =>
    assert.ok(calls.filter((call) => call.endsWith("/usage")).length >= 2),
  );
});

test("cancelling the confirmation spends nothing", async () => {
  const { calls } = mockResets();
  const user = userEvent.setup();
  mountResets("codex");
  const resets = await screen.findByRole("group", {
    name: "Resets for Account",
  });
  await user.click(
    within(resets).getAllByRole("button", { name: "Reset now" })[0],
  );
  const dialog = await screen.findByRole("dialog", { name: "Use this reset?" });
  await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
  await waitFor(() => assert.equal(screen.queryByRole("dialog"), null));
  assert.equal(
    calls.some((call) => call.startsWith("POST")),
    false,
  );
  assert.ok(screen.getByText("Fable reset"));
});

test("a refused reset keeps the confirmation open and says why", async () => {
  mockResets({
    redeem: () =>
      new Response("Claude is limiting reset requests; try again later", {
        status: 502,
      }),
  });
  const user = userEvent.setup();
  mountResets("codex");
  const resets = await screen.findByRole("group", {
    name: "Resets for Account",
  });
  await user.click(
    within(resets).getAllByRole("button", { name: "Reset now" })[0],
  );
  const dialog = await screen.findByRole("dialog", { name: "Use this reset?" });
  await user.click(within(dialog).getByRole("button", { name: "Use reset" }));
  assert.ok(
    await within(dialog).findByText(/limiting reset requests; try again later/),
  );
  assert.ok(within(dialog).getByRole("button", { name: "Use reset" }));
  assert.ok(screen.getByText("Fable reset"));
});

test("an account with no resets shows the provider's reason, and other providers are never asked", async () => {
  const { calls } = mockResets({
    credits: [],
    note: "Anthropic does not offer resets to this account (surface)",
  });
  mountResets();
  assert.ok(await screen.findByText(/does not offer resets to this account/));
  assert.equal(screen.queryByRole("button", { name: "Reset now" }), null);
  document.body.innerHTML = "";
  const other = mockResets();
  mountResets("go");
  await waitFor(() =>
    assert.ok(other.calls.some((call) => call.endsWith("/usage"))),
  );
  assert.equal(
    other.calls.some((call) => call.endsWith("/resets")),
    false,
  );
  assert.ok(calls.some((call) => call.endsWith("/resets")));
});
