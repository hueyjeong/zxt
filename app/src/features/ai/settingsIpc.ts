import { invoke } from "@tauri-apps/api/core";

export const providerKinds = { openai: "OpenAI", compatible: "OpenAI-Compatible", google: "Google", anthropic: "Anthropic", ollama: "Ollama" } as const;
export type ProviderDraft = { id?: string; kind: keyof typeof providerKinds; name: string; baseUrl?: string };
/** models.dev 카탈로그나 Ollama에서 읽은 모델 정보다. 비용은 100만 토큰당 달러다. */
export type ModelInfo = {
  context: number; output: number | null; toolCall: boolean; reasoning: boolean; attachment: boolean;
  inputCost?: number; outputCost?: number;
};
export type Model = { id: string; contextWindow: number; manual?: boolean; info?: ModelInfo | null };
export type ListedModel = { id: string; contextWindow: number; info: ModelInfo | null };
/** `contextWindow`가 null이면 카탈로그 값으로 정하고 수동 표시를 지운다. */
export type ModelEdit = { id: string; contextWindow: number | null; manual: boolean };
type Selected = { providerId: string; model: string };
export type Settings = {
  providers: (ProviderDraft & { id: string; baseUrl: string; keySaved: boolean | null; models: Model[] })[];
  keyCleanupPending?: boolean;
  retiredConversationId?: number;
  selected: Selected | null;
};

export const settingsIpc = {
  load: () => invoke<Settings>("ai_settings_load", {}),
  saveProvider: (provider: ProviderDraft) => invoke<Settings>("ai_provider_save", { provider }),
  deleteProvider: (providerId: string) => invoke<Settings>("ai_provider_delete", { providerId }),
  setKey: (providerId: string, remove: boolean) => invoke<Settings>("ai_provider_key_set", { providerId, remove }),
  models: (providerId: string) => invoke<{ models: ListedModel[] }>("ai_provider_models", { providerId }),
  editModels: (providerId: string, models: ModelEdit[], remove: string[] = []) => invoke<Settings>("ai_model_save", { providerId, models, remove }),
  selectModel: (selected: Selected | null) => invoke<Settings>("ai_model_select", { selected }),
};
