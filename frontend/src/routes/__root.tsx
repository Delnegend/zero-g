import { NavUser } from "@/components/NavUser";
import { Button } from "@/components/ui/button";
import { Toaster } from "@/components/ui/toast";
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarHeader,
  SidebarInset,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarMenuSub,
  SidebarMenuSubButton,
  SidebarMenuSubItem,
  SidebarProvider,
  SidebarTrigger,
  useSidebar,
} from "@/components/ui/sidebar";
import {
  createRootRoute,
  HeadContent,
  Link,
  Outlet,
  useRouterState,
} from "@tanstack/react-router";
import { Activity, Boxes, KeyRound, Moon, Settings, Sun } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";

export const Route = createRootRoute({ component: App });

export function Page({
  title,
  description,
  actions,
  busy,
  children,
}: {
  title: string;
  description?: string;
  actions?: ReactNode;
  busy?: boolean;
  children: ReactNode;
}) {
  return (
    <div
      aria-busy={busy}
      className="mx-auto w-full max-w-7xl min-w-0 px-4 py-8 sm:px-6 lg:px-8 lg:py-12"
    >
      <header className="mb-8 flex flex-wrap items-start justify-between gap-4">
        <div>
          <h1 className="text-3xl font-semibold tracking-tight">{title}</h1>
          {description && (
            <p className="mt-2 text-sm text-muted-foreground">{description}</p>
          )}
        </div>
        {actions && (
          <div className="flex flex-wrap items-center gap-2">{actions}</div>
        )}
      </header>
      {children}
    </div>
  );
}

function DashboardSidebar() {
  const path = useRouterState({ select: (state) => state.location.pathname });
  const { isMobile, setOpenMobile, state, setOpen } = useSidebar();
  const [observabilityOpen, setObservabilityOpen] = useState(true);
  const [modelsOpen, setModelsOpen] = useState(true);
  const items = [
    { path: "/keys", label: "Virtual keys", icon: KeyRound },
    { path: "/settings", label: "Settings", icon: Settings },
  ] as const;
  return (
    <Sidebar collapsible="icon">
      <SidebarHeader
        aria-label="Zero-G"
        className="overflow-hidden px-4 py-5 font-semibold whitespace-nowrap"
      >
        <span className="grid" aria-hidden="true">
          <span
            className={`col-start-1 row-start-1 transition-opacity duration-150 motion-reduce:transition-none ${state === "collapsed" && !isMobile ? "opacity-100" : "opacity-0"}`}
          >
            0G
          </span>
          <span
            className={`col-start-1 row-start-1 transition-opacity duration-150 motion-reduce:transition-none ${state === "collapsed" && !isMobile ? "opacity-0" : "opacity-100 delay-150 motion-reduce:delay-0"}`}
          >
            Zero-G
          </span>
        </span>
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup>
          <nav aria-label="Dashboard">
            <SidebarMenu>
              {(
                [
                  {
                    label: "Observability",
                    icon: Activity,
                    active: path === "/" || path === "/llm-logs",
                    open: observabilityOpen,
                    setOpen: setObservabilityOpen,
                    links: [
                      ["/", "Dashboard"],
                      ["/llm-logs", "LLM Logs"],
                    ],
                  },
                  {
                    label: "Models",
                    icon: Boxes,
                    active: path.startsWith("/models/"),
                    open: modelsOpen,
                    setOpen: setModelsOpen,
                    links: [
                      ["/models/catalog", "Catalog"],
                      ["/models/providers", "Providers"],
                    ],
                  },
                ] as const
              ).map(
                ({
                  label,
                  icon: Icon,
                  active,
                  open: groupOpen,
                  setOpen: setGroupOpen,
                  links,
                }) => (
                  <SidebarMenuItem key={label}>
                    <SidebarMenuButton
                      isActive={active}
                      aria-expanded={groupOpen}
                      tooltip={label}
                      onClick={() => {
                        if (state === "collapsed" && !isMobile) {
                          setOpen(true);
                          setGroupOpen(true);
                        } else {
                          setGroupOpen(!groupOpen);
                        }
                      }}
                    >
                      <Icon aria-hidden="true" />
                      <span>{label}</span>
                    </SidebarMenuButton>
                    {groupOpen && (
                      <SidebarMenuSub>
                        {links.map(([to, subLabel]) => (
                          <SidebarMenuSubItem key={to}>
                            <SidebarMenuSubButton
                              render={<Link to={to} />}
                              isActive={path === to}
                              aria-current={path === to ? "page" : undefined}
                              onClick={() => {
                                if (isMobile) setOpenMobile(false);
                              }}
                            >
                              <span>{subLabel}</span>
                            </SidebarMenuSubButton>
                          </SidebarMenuSubItem>
                        ))}
                      </SidebarMenuSub>
                    )}
                  </SidebarMenuItem>
                ),
              )}
              {items.map(({ path: to, label, icon: Icon }) => (
                <SidebarMenuItem key={to}>
                  <SidebarMenuButton
                    render={<Link to={to} />}
                    isActive={path === to}
                    aria-current={path === to ? "page" : undefined}
                    tooltip={label}
                    onClick={() => {
                      if (isMobile) setOpenMobile(false);
                    }}
                  >
                    <Icon aria-hidden="true" />
                    <span>{label}</span>
                  </SidebarMenuButton>
                </SidebarMenuItem>
              ))}
            </SidebarMenu>
          </nav>
        </SidebarGroup>
      </SidebarContent>
      <SidebarFooter>
        <NavUser />
      </SidebarFooter>
    </Sidebar>
  );
}

function App() {
  const [dark, setDark] = useState(() => {
    const saved = localStorage.getItem("zero-g-theme");
    return (
      saved === "dark" ||
      (saved !== "light" &&
        window.matchMedia("(prefers-color-scheme: dark)").matches)
    );
  });
  useEffect(() => {
    document.documentElement.classList.toggle("dark", dark);
    localStorage.setItem("zero-g-theme", dark ? "dark" : "light");
  }, [dark]);
  return (
    <SidebarProvider>
      <HeadContent />
      <DashboardSidebar />
      <SidebarInset className="min-w-0">
        <header className="flex h-12 items-center justify-between border-b px-4">
          <SidebarTrigger />
          <Button
            variant="ghost"
            size="icon"
            label={dark ? "Switch to light mode" : "Switch to dark mode"}
            onClick={() => setDark(!dark)}
          >
            {dark ? <Sun aria-hidden="true" /> : <Moon aria-hidden="true" />}
          </Button>
        </header>
        <Outlet />
      </SidebarInset>
      <Toaster />
    </SidebarProvider>
  );
}
