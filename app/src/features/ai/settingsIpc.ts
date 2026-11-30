import { invoke } from "@tauri-apps/api/core";

export const providerKinds = { openai: "OpenAI", compatible: "OpenAI-Compatible", google: "Google", anthropic: "Anthropic", ollama: "Ollama" } as const;
export type ProviderDraft = { id?: string; kind: keyof typeof providerKinds; name: string; baseUrl?: string };
export type Model = { id: string; contextWindow: number };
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
  models: (providerId: string) => invoke<Settings>("ai_provider_models", { providerId }),
  saveModel: (providerId: string, model: string, contextWindow: number) => invoke<Settings>("ai_model_save", { providerId, model, contextWindow }),
  selectModel: (selected: Selected | null) => invoke<Settings>("ai_model_select", { selected }),
};
