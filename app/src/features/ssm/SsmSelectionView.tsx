import { useId, useRef, useState, type RefObject } from "react";
import { score } from "../workspace/QuickOpen";
import { reloginCause, validRegion, type SsmFailure, type SsmOnlineNode, type SsmProfileKind, type SsmSelection } from "./ssm";
import "./ssm.css";

export const failureText: Record<SsmFailure, string> = {
  InvalidRequest: "요청 형식 오류",
  RequestLimit: "동시 요청 한도 초과",
  Cancelled: "조회 취소",
  AwsCliMissing: "AWS CLI 없음",
  AwsCliNotV2: "AWS CLI v2 필요",
  AwsCliUpgradeRequired: "AWS CLI 업그레이드 필요",
  PluginMissing: "Session Manager 플러그인 없음",
  CallerChanged: "AWS 프로필의 신원이 바뀌었습니다",
  InteractiveRequired: "입력이 필요한 AWS 프로필",
  InvalidProfile: "AWS 프로필 이름 오류",
  ProfileNotFound: "선택한 AWS 프로필을 찾을 수 없음",
  UnsupportedProfile: "지원하지 않는 AWS 프로필",
  InvalidRegion: "리전 오류",
  InvalidConfiguration: "AWS 구성 또는 설치 오류",
  CredentialsUnavailable: "AWS 자격 증명 없음",
  CredentialsExpired: "AWS 자격 증명 만료",
  SsoLoginRequired: "AWS 로그인 만료",
  SsoLoginNotApplicable: "재로그인 대상 아님",
  AccessDenied: "IAM 권한 거부",
  EndpointUnavailable: "AWS 엔드포인트 연결 불가",
  TimedOut: "시간 초과",
  Unknown: "분류되지 않은 오류",
};

const kindLabel: Record<SsmProfileKind, string> = {
  sso: "SSO", login: "aws login", static: "액세스 키", process: "credential_process", role: "역할",
};

/** 리전 입력 후보. 상업 리전만 둔다. */
const knownRegions = [
  "us-east-1", "us-east-2", "us-west-1", "us-west-2", "ca-central-1", "ca-west-1", "mx-central-1", "sa-east-1",
  "eu-central-1", "eu-central-2", "eu-west-1", "eu-west-2", "eu-west-3", "eu-south-1", "eu-south-2", "eu-north-1",
  "af-south-1", "il-central-1", "me-south-1", "me-central-1",
  "ap-east-1", "ap-east-2", "ap-south-1", "ap-south-2", "ap-northeast-1", "ap-northeast-2", "ap-northeast-3",
  "ap-southeast-1", "ap-southeast-2", "ap-southeast-3", "ap-southeast-4", "ap-southeast-5", "ap-southeast-6", "ap-southeast-7",
];

type Fields = Readonly<{ profile: RefObject<HTMLSelectElement | null>; region: RefObject<HTMLInputElement | null> }>;

function Failure({ prefix, error, state, fields, relogin }: {
  prefix: string; error: SsmFailure; state: SsmSelection; fields: Fields; relogin?: boolean;
}) {
  const [label, run] = relogin && reloginCause(error) ? ["다시 로그인", state.requestRelogin]
    : error === "AwsCliMissing" || error === "AwsCliNotV2" || error === "AwsCliUpgradeRequired"
      ? ["설치 안내 열기", () => state.openInstallGuide("awsCli")]
      : error === "PluginMissing" ? ["설치 안내 열기", () => state.openInstallGuide("plugin")]
        : error === "InvalidRegion" ? ["리전 입력", () => fields.region.current?.focus()]
      : error === "CallerChanged" || error === "InteractiveRequired" ? ["프로필 다시 선택", () => fields.profile.current?.focus()]
        : ["다시 시도", state.retry];
  return <>
    <p role="alert">{prefix}: {failureText[error]}</p>
    <button type="button" onClick={run}>{label}</button>
    {label === "설치 안내 열기" && state.guideError && <p role="alert">설치 안내 열기 실패: {failureText[state.guideError]}</p>}
  </>;
}

function RegionField({ state, input, regions }: { state: SsmSelection; input: Fields["region"]; regions: readonly string[] }) {
  const { profile, profiles, region, regionInput, regionPending, editRegion, chooseRegion } = state;
  const list = useId();
  const candidate = regionInput.trim();
  const canApply = !!profile && validRegion(candidate) && candidate !== region;
  const noProfiles = (profiles.kind === "ready" && profiles.values.length === 0) || profiles.kind === "login-error";
  return <div>
    <label>리전{" "}<input ref={input} value={regionInput} disabled={!profile && !noProfiles} spellCheck={false} list={list}
      onChange={(event) => editRegion(event.currentTarget.value)} onKeyDown={(event) => {
        if (event.key !== "Enter") return;
        event.preventDefault();
        if (canApply) chooseRegion(candidate);
        else if (noProfiles) state.firstLogin();
      }} /></label>
    <datalist id={list}>
      {[...new Set([region, ...regions, ...knownRegions])].filter(Boolean).map((value) => <option key={value} value={value} />)}
    </datalist>
    {noProfiles
      ? <button type="button" disabled={!validRegion(candidate)} onClick={state.firstLogin}>AWS 로그인</button>
      : <button type="button" disabled={!canApply} onClick={() => chooseRegion(candidate)}>리전 적용</button>}
    {regionPending && <div role="status">리전 변경 미적용</div>}
  </div>;
}

const nodeName = (node: SsmOnlineNode) => node.name ?? node.instanceId;

/** 이름순으로 두고, 검색어가 있으면 빠른 열기와 같은 점수로 다시 줄 세운다. 고른 노드는 검색어와 맞지 않아도 남긴다. */
export function rankNodes(nodes: readonly SsmOnlineNode[], query: string, selectedId?: string | null) {
  return nodes
    .map((node) => ({ node, score: score([node.name, node.instanceId, node.ip, node.platform].filter(Boolean).join(" "), query) }))
    .filter((result) => result.score > 0 || result.node.instanceId === selectedId)
    .sort((a, b) => b.score - a.score || nodeName(a.node).localeCompare(nodeName(b.node))
      || a.node.instanceId.localeCompare(b.node.instanceId))
    .map((result) => result.node);
}

function NodeList({ state }: { state: SsmSelection }) {
  const { step, regionPending, chooseNode } = state;
  const [query, setQuery] = useState("");
  const group = useId();
  const nodes = step.kind === "nodes-ready" ? step.nodes : [];
  const disabled = regionPending || nodes.length === 0;
  const selectedId = step.kind === "nodes-ready" ? step.selectedId : null;
  return <div>
    <label>노드 검색{" "}<input type="search" value={query} disabled={disabled} spellCheck={false}
      onChange={(event) => setQuery(event.currentTarget.value)} /></label>
    <div role="radiogroup" aria-label="온라인 노드" className="ssm-node-list">
      {rankNodes(nodes, query, selectedId).map((node) => (
        <label key={node.instanceId}>
          <input type="radio" name={group} value={node.instanceId} disabled={disabled}
            checked={selectedId === node.instanceId} onChange={() => chooseNode(node.instanceId)} />
          {node.name && <span>{node.name}</span>}
          <span>{node.instanceId}</span>
          {node.ip && <span>{node.ip}</span>}
          {node.platform && <span>{node.platform}</span>}
        </label>
      ))}
    </div>
  </div>;
}

export function SsmSelectionView({ state, regions = [] }: { state: SsmSelection; regions?: readonly string[] }) {
  const { profiles, step, profile, chooseProfile } = state;
  const fields: Fields = { profile: useRef<HTMLSelectElement>(null), region: useRef<HTMLInputElement>(null) };
  return (
    <fieldset>
      <legend>AWS Systems Manager</legend>
      <div>
        <label>
          프로필{" "}
          <select ref={fields.profile} value={profile} disabled={profiles.kind !== "ready" || profiles.values.length === 0}
            onChange={(event) => chooseProfile(event.currentTarget.value)}>
            <option value="">프로필 선택</option>
            {profiles.kind === "ready" && profiles.values.map(({ name, kind }) => (
              <option key={name} value={name}>{name} ({kindLabel[kind]})</option>
            ))}
          </select>
        </label>
      </div>
      {profiles.kind === "loading" && <p role="status">프로필 조회 중</p>}
      {profiles.kind === "ready" && profiles.values.length === 0 && <p role="status">AWS 프로필 없음</p>}
      {profiles.kind === "error" && <Failure prefix="프로필 조회" error={profiles.error} state={state} fields={fields} />}
      {profiles.kind === "logging-in" && <>
        <p role="status">AWS 로그인 중</p>
        <button type="button" onClick={state.cancelLogin}>취소</button>
      </>}
      {profiles.kind === "login-error" && <Failure prefix="AWS 로그인" error={profiles.error} state={state} fields={fields} />}
      <RegionField state={state} input={fields.region} regions={regions} />
      {step.kind === "region-loading" && <p role="status">기본 리전 조회 중</p>}
      {step.kind === "region-required" && <p role="status">선택된 리전 없음</p>}
      {step.kind === "region-error" && <Failure prefix="기본 리전 조회" error={step.error} state={state} fields={fields} />}
      <NodeList state={state} />
      {step.kind === "nodes-loading" && <p role="status">온라인 노드 조회 중</p>}
      {step.kind === "nodes-ready" && step.caller && <dl className="ssm-caller">
        <dt>계정</dt><dd>{step.caller.account}</dd>
        <dt>ARN</dt><dd>{step.caller.arn}</dd>
      </dl>}
      {step.kind === "nodes-ready" && step.nodes.length === 0 && <p role="status">온라인 노드 없음</p>}
      {step.kind === "logging-in" && <p role="status">{profile}: AWS 재로그인 중</p>}
      {step.kind === "nodes-error" && <Failure prefix={profile} error={step.error} state={state} fields={fields} relogin />}
    </fieldset>
  );
}
