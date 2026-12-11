import { useEffect, useRef, useState } from "react";

export type SsmScope = Readonly<{ profile: string; region: string }>;
export type SsmTarget = SsmScope & Readonly<{ instanceId: string }>;
export const ssmProfileKinds = ["sso", "login", "static", "process", "role"] as const;
export type SsmProfileKind = typeof ssmProfileKinds[number];
export type SsmProfile = Readonly<{ name: string; kind: SsmProfileKind }>;
export type SsmInstallGuide = "awsCli" | "plugin";
export type SsmOnlineNode = Readonly<{ instanceId: string; name?: string; ip?: string; platform?: string }>;
/** 노드 목록을 조회한 STS 호출자. 노드가 없으면 비어 있다. */
export type SsmCaller = Readonly<{ account: string; arn: string }>;
export type SsmInventory = Readonly<{ caller: SsmCaller | null; nodes: readonly SsmOnlineNode[] }>;
/** Rust `ssm::ipc::Code`와 같은 목록이다. */
export const ssmFailures = [
  "InvalidRequest", "RequestLimit", "Cancelled", "AwsCliMissing", "AwsCliNotV2", "AwsCliUpgradeRequired",
  "PluginMissing", "CallerChanged", "InteractiveRequired", "InvalidProfile", "ProfileNotFound", "UnsupportedProfile", "InvalidRegion",
  "InvalidConfiguration", "CredentialsUnavailable", "CredentialsExpired", "SsoLoginRequired", "SsoLoginNotApplicable",
  "AccessDenied", "EndpointUnavailable", "TimedOut", "Unknown",
] as const;
export type SsmFailure = typeof ssmFailures[number];
type Failure = SsmFailure;
/** 노드 조회가 이 오류로 끝나면 백엔드가 같은 조회 ID로 재로그인을 허용한다. */
export type ReloginCause = "SsoLoginRequired" | "CredentialsExpired";
export const reloginCause = (error: SsmFailure): error is ReloginCause =>
  error === "SsoLoginRequired" || error === "CredentialsExpired";
export type SsmResult<T> = { readonly ok: true; readonly value: T }
  | { readonly ok: false; readonly error: Failure };

export type SsmDiscovery = Readonly<{
  listProfiles: (signal: AbortSignal) => Promise<SsmResult<readonly SsmProfile[]>>;
  firstLogin: (region: string, signal: AbortSignal) => Promise<SsmResult<void>>;
  openInstallGuide: (guide: SsmInstallGuide, signal: AbortSignal) => Promise<SsmResult<void>>;
  configuredRegion: (profile: string, signal: AbortSignal) => Promise<SsmResult<string | null>>;
  listOnlineNodes: (scope: SsmScope, signal: AbortSignal) => Promise<SsmResult<SsmInventory>>;
  relogin: (scope: SsmScope, cause: ReloginCause, signal: AbortSignal) => Promise<SsmResult<void>>;
}>;

type Profiles = { kind: "loading" }
  | { kind: "ready"; values: readonly SsmProfile[] }
  | { kind: "error"; error: Failure }
  | { kind: "logging-in" }
  | { kind: "login-error"; error: Failure };

type Step = { kind: "idle" }
  | { kind: "region-loading"; profile: string }
  | { kind: "region-required"; profile: string }
  | { kind: "region-error"; profile: string; error: Failure }
  | { kind: "nodes-loading"; scope: SsmScope }
  | { kind: "logging-in"; scope: SsmScope }
  | { kind: "nodes-error"; scope: SsmScope; error: Failure }
  | { kind: "nodes-ready"; scope: SsmScope; nodes: readonly SsmOnlineNode[]; caller: SsmCaller | null; selectedId: string | null };

export type SsmSelection = Readonly<{
  profiles: Profiles;
  step: Step;
  profile: string;
  region: string;
  regionInput: string;
  regionPending: boolean;
  editRegion: (value: string) => void;
  selection: SsmTarget | null;
  chooseProfile: (profile: string) => void;
  chooseRegion: (region: string) => void;
  chooseNode: (instanceId: string) => void;
  requestRelogin: () => void;
  retry: () => void;
  /** 프로필이 하나도 없을 때 리전 입력값으로 `default` 프로필을 만든다. */
  firstLogin: () => void;
  cancelLogin: () => void;
  openInstallGuide: (guide: SsmInstallGuide) => void;
  /** 설치 안내를 열지 못한 마지막 오류. */
  guideError: Failure | null;
}>;

export const validRegion = (value: string) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(value);

async function resultOf<T>(request: () => Promise<SsmResult<T>>): Promise<SsmResult<T>> {
  try {
    return await request();
  } catch {
    return { ok: false, error: "Unknown" };
  }
}

export function useSsmSelection(discovery: SsmDiscovery, enabled = true, onSelectionChange?: () => void): SsmSelection {
  const { listProfiles, configuredRegion, listOnlineNodes, relogin, firstLogin, openInstallGuide } = discovery;
  const [profiles, setProfiles] = useState<Profiles>({ kind: "loading" });
  const [step, setStep] = useState<Step>({ kind: "idle" });
  const [regionEdit, setRegionEdit] = useState<string | null>(null);
  const [profileAttempt, setProfileAttempt] = useState(0);
  const [guideError, setGuideError] = useState<Failure | null>(null);
  const login = useRef<AbortController | null>(null);
  const nodeLookup = useRef<AbortController | null>(null);
  const loggedInProfile = useRef<string | null>(null);

  useEffect(() => () => {
    login.current?.abort();
    nodeLookup.current?.abort();
    login.current = null;
    nodeLookup.current = null;
    loggedInProfile.current = null;
  }, [enabled]);

  useEffect(() => {
    setProfiles({ kind: "loading" });
    if (!enabled) {
      setStep({ kind: "idle" });
      setRegionEdit(null);
      return;
    }
    const controller = new AbortController();
    const { signal } = controller;
    void resultOf(() => listProfiles(signal)).then((result) => {
      if (signal.aborted) return;
      setProfiles(result.ok ? { kind: "ready", values: result.value } : { kind: "error", error: result.error });
      // 첫 로그인으로 만든 프로필을 바로 골라 노드 목록까지 이어 간다.
      // 목록 읽기가 실패하면 다시 시도할 때도 새 프로필을 고르도록 남겨 둔다.
      if (!result.ok) return;
      const created = loggedInProfile.current;
      loggedInProfile.current = null;
      if (created && result.value.some((item) => item.name === created)) {
        setRegionEdit(null);
        setStep({ kind: "region-loading", profile: created });
      }
    });
    return () => controller.abort();
  }, [enabled, listProfiles, profileAttempt]);

  useEffect(() => {
    if (!enabled || (step.kind !== "region-loading" && step.kind !== "nodes-loading")) return;
    const controller = new AbortController();
    const { signal } = controller;
    let retainExpired = false;
    function advance(next: Step) {
      // 조회 콜백이 취소를 무시하거나 렌더링 전에 응답해도 현재 요청만 상태를 바꾼다.
      if (!signal.aborted) setStep((current) => current === step ? next : current);
    }
    if (step.kind === "region-loading") {
      const { profile } = step;
      void resultOf(() => configuredRegion(profile, signal)).then((result) => {
        if (!result.ok) advance({ kind: "region-error", profile, error: result.error });
        else if (result.value === null) advance({ kind: "region-required", profile });
        else advance({ kind: "nodes-loading", scope: { profile, region: result.value } });
      });
    } else {
      const { scope } = step;
      nodeLookup.current = controller;
      void resultOf(() => listOnlineNodes(scope, signal)).then((result) => {
        if (signal.aborted) return;
        retainExpired = !result.ok && reloginCause(result.error);
        advance(result.ok
          ? { kind: "nodes-ready", scope, nodes: result.value.nodes, caller: result.value.caller, selectedId: null }
          : { kind: "nodes-error", scope, error: result.error });
      });
    }
    // 만료 조회 ID는 화면을 떠나거나 재로그인에 넘길 때까지 살아 있어야 한다.
    return () => {
      if (retainExpired) return;
      controller.abort();
      if (nodeLookup.current === controller) nodeLookup.current = null;
    };
  }, [enabled, configuredRegion, listOnlineNodes, step]);

  const scope = "scope" in step ? step.scope : null;
  const profile = scope?.profile ?? ("profile" in step ? step.profile : "");
  const region = scope?.region ?? "";
  const regionInput = regionEdit ?? region;
  const noProfiles = (profiles.kind === "ready" && profiles.values.length === 0) || profiles.kind === "login-error";
  const regionPending = regionInput.trim() !== region;
  const selection: SsmTarget | null = !regionPending && step.kind === "nodes-ready" && step.selectedId !== null
    ? { ...step.scope, instanceId: step.selectedId }
    : null;

  return {
    profiles, step, profile, region, selection,
    regionInput, regionPending,
    editRegion(value: string) {
      if (!profile) {
        if (noProfiles) setRegionEdit(value);
        return;
      }
      if (value.trim() !== region) onSelectionChange?.();
      setRegionEdit(value);
    },
    chooseProfile(value: string) {
      if (value === profile) return;
      if (value && (profiles.kind !== "ready" || !profiles.values.some((item) => item.name === value))) return;
      onSelectionChange?.();
      setRegionEdit(null);
      login.current?.abort();
      login.current = null;
      nodeLookup.current?.abort();
      nodeLookup.current = null;
      setStep(value ? { kind: "region-loading", profile: value } : { kind: "idle" });
    },
    chooseRegion(value: string) {
      if (!profile || value === region) return;
      onSelectionChange?.();
      setRegionEdit(null);
      login.current?.abort();
      login.current = null;
      nodeLookup.current?.abort();
      nodeLookup.current = null;
      setStep(value ? { kind: "nodes-loading", scope: { profile, region: value } } : { kind: "region-required", profile });
    },
    chooseNode(instanceId: string) {
      if (regionPending || step.kind !== "nodes-ready" || (instanceId || null) === step.selectedId) return;
      if (instanceId && !step.nodes.some((node) => node.instanceId === instanceId)) return;
      onSelectionChange?.();
      setStep((current) => {
        if (current !== step || current.kind !== "nodes-ready") return current;
        return { ...current, selectedId: instanceId || null };
      });
    },
    requestRelogin() {
      if (login.current || step.kind !== "nodes-error" || !reloginCause(step.error)) return;
      const controller = new AbortController();
      const { scope, error: cause } = step;
      login.current = controller;
      setStep({ kind: "logging-in", scope });
      void resultOf(() => relogin(scope, cause, controller.signal)).then((result) => {
        if (controller.signal.aborted) return;
        login.current = null;
        setStep(result.ok ? { kind: "nodes-loading", scope } : { kind: "nodes-error", scope, error: result.error });
      });
      nodeLookup.current?.abort();
      nodeLookup.current = null;
    },
    retry() {
      if (step.kind === "region-error") setStep({ kind: "region-loading", profile: step.profile });
      else if (step.kind === "nodes-error") {
        nodeLookup.current?.abort();
        nodeLookup.current = null;
        setStep({ kind: "nodes-loading", scope: step.scope });
      } else if (profiles.kind === "error" || profiles.kind === "login-error") setProfileAttempt((attempt) => attempt + 1);
    },
    firstLogin() {
      const target = regionInput.trim();
      if (login.current || !noProfiles || !validRegion(target)) return;
      const controller = new AbortController();
      login.current = controller;
      setProfiles({ kind: "logging-in" });
      void resultOf(() => firstLogin(target, controller.signal)).then((result) => {
        if (controller.signal.aborted) return;
        login.current = null;
        if (!result.ok) {
          setProfiles({ kind: "login-error", error: result.error });
          return;
        }
        loggedInProfile.current = "default";
        setRegionEdit(null);
        setProfileAttempt((attempt) => attempt + 1);
      });
    },
    cancelLogin() {
      if (profiles.kind !== "logging-in") return;
      login.current?.abort();
      login.current = null;
      setProfiles({ kind: "ready", values: [] });
    },
    openInstallGuide(guide: SsmInstallGuide) {
      setGuideError(null);
      void resultOf(() => openInstallGuide(guide, new AbortController().signal))
        .then((result) => setGuideError(result.ok ? null : result.error));
    },
    guideError,
  };
}
