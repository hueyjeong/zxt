import { useState } from "react";
import { formatTokens } from "./contextTokens";

export function ContextRing({ used, window, disabled, onCompact }: {
  used: number; window: number; disabled: boolean; onCompact: () => void;
}) {
  const [confirm, setConfirm] = useState(false);
  const percent = Math.floor(used / window * 100);
  return <>
    <button type="button" className="a01-chip" title={formatTokens(used, window)} aria-label={`컨텍스트 ${percent}%`}
      disabled={disabled} aria-expanded={confirm} onClick={() => setConfirm(!confirm)}>
      <svg aria-hidden="true" viewBox="0 0 20 20" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="2.5">
        <circle cx="10" cy="10" r="8" opacity=".2" />
        <circle cx="10" cy="10" r="8" pathLength="100" strokeDasharray={`${Math.min(percent, 100)} 100`} transform="rotate(-90 10 10)" />
      </svg>{percent}%
    </button>
    {confirm && !disabled && <span role="group" className="a01-confirm" aria-label="compact 하시겠습니까?">compact 하시겠습니까? <button type="button" className="a01-chip" onClick={() => setConfirm(false)}>취소</button> <button type="button" className="a01-chip action" onClick={() => { setConfirm(false); onCompact(); }}>확인</button></span>}
  </>;
}
