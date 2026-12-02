import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import { Check, Settings2 } from "lucide-react";
import { shortTokens } from "./contextTokens";
import type { ModelInfo } from "./settingsIpc";

export type PickerModel = Readonly<{
  key: string;
  id: string;
  group: string;
  /** 검색과 선택 결과에 쓰는 이름이다. */
  label: string;
  contextWindow?: number;
  info?: ModelInfo | null;
}>;

const MAX_HEIGHT = 440;
const GAP = 4;

export function ModelBadges({ info }: { info?: ModelInfo | null }) {
  if (!info) return null;
  return <span className="model-badges">
    {info.toolCall && <span className="model-badge">도구</span>}
    {info.reasoning && <span className="model-badge">추론</span>}
    {info.attachment && <span className="model-badge">이미지</span>}
  </span>;
}

/** 기준 단추 위(공간이 모자라면 아래)에 여는 모델 선택 팝오버다. 검색 입력이 포커스를 갖고 화살표·Enter·Esc로 고른다. */
export function ModelPicker({ anchor, models, selected, onSelect, onSettings, onClose }: {
  anchor: RefObject<HTMLElement | null>;
  models: readonly PickerModel[];
  selected: string;
  onSelect: (key: string) => void;
  onSettings: () => void;
  onClose: () => void;
}) {
  const root = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const base = useId();
  const closeRef = useRef(onClose);
  useLayoutEffect(() => { closeRef.current = onClose; });

  const visible = useMemo(() => {
    const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    return models.filter((model) => {
      const text = `${model.group} ${model.label} ${model.id}`.toLowerCase();
      return words.every((word) => text.includes(word));
    });
  }, [models, query]);
  const groups = useMemo(() => {
    const result = new Map<string, PickerModel[]>();
    for (const model of visible) result.set(model.group, [...result.get(model.group) ?? [], model]);
    return [...result];
  }, [visible]);
  const ordered = useMemo(() => groups.flatMap(([, items]) => items), [groups]);
  const positions = useMemo(() => new Map(ordered.map((model, index) => [model.key, index])), [ordered]);
  const [active, setActive] = useState(() => Math.max(0, ordered.findIndex((model) => model.key === selected)));
  const current = Math.min(active, ordered.length - 1);
  const optionId = (index: number) => `${base}-${index}`;

  useLayoutEffect(() => {
    const element = root.current!;
    const box = anchor.current?.getBoundingClientRect();
    if (box) {
      const above = box.top - GAP * 2;
      const below = window.innerHeight - box.bottom - GAP * 2;
      const up = above >= Math.min(MAX_HEIGHT, below);
      element.style.maxHeight = `${Math.max(120, Math.min(MAX_HEIGHT, up ? above : below))}px`;
      if (up) element.style.bottom = `${window.innerHeight - box.top + GAP}px`;
      else element.style.top = `${box.bottom + GAP}px`;
      const width = element.getBoundingClientRect().width;
      element.style.left = `${Math.max(GAP, Math.min(box.left, window.innerWidth - width - GAP))}px`;
    }
    search.current?.focus();
    const dismiss = () => closeRef.current();
    const outside = (event: PointerEvent) => {
      if (!element.contains(event.target as Node)) dismiss();
    };
    window.addEventListener("pointerdown", outside, true);
    window.addEventListener("blur", dismiss);
    return () => {
      window.removeEventListener("pointerdown", outside, true);
      window.removeEventListener("blur", dismiss);
    };
  }, [anchor]);

  useEffect(() => {
    if (current < 0) return;
    list.current?.ownerDocument.getElementById(optionId(current))?.scrollIntoView?.({ block: "nearest" });
  });

  function close() {
    onClose();
    anchor.current?.focus();
  }

  function choose(key: string) {
    onSelect(key);
    onClose();
  }

  return <div ref={root} className="model-picker" role="dialog" aria-label="모델 선택" onContextMenu={(event) => event.preventDefault()}>
    <input ref={search} className="ui-field" type="search" aria-label="모델 검색" placeholder="검색" value={query}
      role="combobox" aria-expanded="true" aria-controls={`${base}-list`} aria-activedescendant={current >= 0 ? optionId(current) : undefined}
      onChange={(event) => { setQuery(event.target.value); setActive(0); }}
      onKeyDown={(event) => {
        if (event.nativeEvent.isComposing) return;
        const last = ordered.length - 1;
        switch (event.key) {
          case "ArrowDown": setActive(current >= last ? 0 : current + 1); break;
          case "ArrowUp": setActive(current <= 0 ? last : current - 1); break;
          case "Home": if (!query) { setActive(0); break; } return;
          case "End": if (!query) { setActive(last); break; } return;
          case "Enter": if (ordered[current]) choose(ordered[current].key); break;
          case "Escape": case "Tab": close(); break;
          default: return;
        }
        event.preventDefault();
      }} />
    <div ref={list} id={`${base}-list`} className="model-picker-list" role="listbox" aria-label="모델">
      {groups.map(([group, items]) => <div key={group} role="group" aria-label={group}>
        <div className="model-picker-group" aria-hidden="true">{group}</div>
        {items.map((model) => {
          const position = positions.get(model.key)!;
          const context = model.contextWindow ?? model.info?.context;
          return <div key={model.key} id={optionId(position)} role="option" aria-label={model.label}
            aria-selected={model.key === selected} data-active={position === current || undefined} className="model-picker-option"
            onPointerMove={() => { if (position !== current) setActive(position); }}
            onPointerDown={(event) => event.preventDefault()} onClick={() => choose(model.key)}>
            <Check className="model-picker-check" aria-hidden="true" />
            <span className="model-picker-id" title={model.id}>{model.id}</span>
            <ModelBadges info={model.info} />
            {context !== undefined && <span className="model-picker-context">{shortTokens(context)}</span>}
          </div>;
        })}
      </div>)}
      {ordered.length === 0 && <div className="model-picker-empty" role="status">{models.length ? "결과 없음" : "모델 없음"}</div>}
    </div>
    <button type="button" className="model-picker-settings" onPointerDown={(event) => event.preventDefault()}
      onClick={() => { onClose(); onSettings(); }}>
      <Settings2 aria-hidden="true" />모델 설정
    </button>
  </div>;
}
