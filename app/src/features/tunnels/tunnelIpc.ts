import { invoke } from "@tauri-apps/api/core";

export type TunnelRequest = Readonly<{ listen: number } & (
  | { direction: "local"; host: string; port: number; protocol?: "rdp" | "vnc" }
  | { direction: "remote"; host: string; port: number }
  | { direction: "dynamic" }
  // host가 없으면 SSM 노드 자신의 포트, 있으면 노드에서 접속하는 원격 호스트다.
  | { direction: "ssm"; port: number; host?: string; protocol?: "rdp" | "vnc" }
)>;

export type DesktopTunnelSource = Readonly<{
  tabHandle: string;
  tunnelId: string;
  targetId: string;
  destination: Readonly<{ host: string; port: number }>;
}>;

export type TunnelStatus = Readonly<{
  id: string;
  endpoint: string;
  route: string;
  owners: readonly string[];
  state: "starting" | "ready" | "failed" | "disconnected";
  error: string | null;
  desktop?: Readonly<Pick<DesktopTunnelSource, "targetId" | "destination"> & { protocol: "rdp" | "vnc" }>;
  ssm?: boolean;
}>;

export type SavedTunnelDraft = Readonly<{
  id: string | null;
  targetId: string;
  host: string;
  remotePort: number;
  localPort: number;
  autoStart: boolean;
}>;

export type SavedTunnel = SavedTunnelDraft & Readonly<{
  id: string;
  state: "stopped" | "starting" | "ready" | "approval" | "missing" | "failed";
  error: string | null;
}>;

export const savedTunnelIpc = {
  list: () => invoke<SavedTunnel[]>("tunnel_saved_list", {}),
  /** 승인 창에서 취소하면 null이다. */
  save: (tunnel: SavedTunnelDraft) => invoke<object | null>("tunnel_saved_save", { tunnel }),
  delete: (id: string) => invoke<null>("tunnel_saved_delete", { id }),
  start: (id: string) => invoke<null>("tunnel_saved_start", { id }),
  stop: (id: string) => invoke<null>("tunnel_saved_stop", { id }),
  autostart: () => invoke<null>("tunnel_saved_autostart", {}),
};

export const tunnelIpc = {
  open: (target: string, label: string) => invoke<string>("tunnel_tab_open", { target, label }),
  start: (tab: string, request: TunnelRequest) => invoke<string | null>("tunnel_start", { tab, request }),
  status: (tab: string) => invoke<TunnelStatus[]>("tunnel_status", { tab }),
  share: (tab: string, to: string, id: string) => invoke<null>("tunnel_share", { tab, to, id }),
  close: (tab: string) => invoke<null>("tunnel_tab_close", { tab }),
};
