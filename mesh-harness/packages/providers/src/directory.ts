/**
 * Providers a user can add with one click. All of them speak the OpenAI chat
 * format, so they run on the same adapter as any custom gateway, and their model
 * lists come live from `{baseUrl}/models`. A URL holding `{NAME}` is account
 * specific: the user fills it in.
 *
 * `npm run check:directory` asks each hosted URL whether it answers, with no key.
 */
export interface DirectoryProvider {
  id: string;
  name: string;
  baseUrl: string;
  category: "ai-lab" | "hosting" | "gateway" | "regional" | "cloud" | "local";
  /** Where to get a key. */
  keyUrl?: string;
  /** Runs on the user's own machine, so no key is needed. */
  local?: boolean;
}

export const PROVIDER_DIRECTORY: DirectoryProvider[] = [
  // AI labs
  { id: "mistral", name: "Mistral AI", baseUrl: "https://api.mistral.ai/v1", category: "ai-lab", keyUrl: "https://console.mistral.ai/api-keys" },
  { id: "cohere", name: "Cohere", baseUrl: "https://api.cohere.ai/compatibility/v1", category: "ai-lab", keyUrl: "https://dashboard.cohere.com/api-keys" },
  { id: "ai21", name: "AI21 Labs", baseUrl: "https://api.ai21.com/studio/v1", category: "ai-lab", keyUrl: "https://studio.ai21.com/account/api-key" },
  { id: "deepseek", name: "DeepSeek", baseUrl: "https://api.deepseek.com/v1", category: "ai-lab", keyUrl: "https://platform.deepseek.com/api_keys" },
  { id: "xai", name: "xAI (Grok)", baseUrl: "https://api.x.ai/v1", category: "ai-lab", keyUrl: "https://console.x.ai" },
  { id: "reka", name: "Reka", baseUrl: "https://api.reka.ai/v1", category: "ai-lab", keyUrl: "https://platform.reka.ai" },
  { id: "upstage", name: "Upstage (Solar)", baseUrl: "https://api.upstage.ai/v1", category: "ai-lab", keyUrl: "https://console.upstage.ai/api-keys" },
  { id: "moonshot", name: "Moonshot AI (Kimi)", baseUrl: "https://api.moonshot.ai/v1", category: "ai-lab", keyUrl: "https://platform.moonshot.ai/console/api-keys" },
  { id: "minimax", name: "MiniMax", baseUrl: "https://api.minimax.io/v1", category: "ai-lab", keyUrl: "https://platform.minimax.io" },
  // Model hosting
  { id: "groq", name: "Groq", baseUrl: "https://api.groq.com/openai/v1", category: "hosting", keyUrl: "https://console.groq.com/keys" },
  { id: "cerebras", name: "Cerebras", baseUrl: "https://api.cerebras.ai/v1", category: "hosting", keyUrl: "https://cloud.cerebras.ai" },
  { id: "sambanova", name: "SambaNova", baseUrl: "https://api.sambanova.ai/v1", category: "hosting", keyUrl: "https://cloud.sambanova.ai/apis" },
  { id: "together", name: "Together AI", baseUrl: "https://api.together.xyz/v1", category: "hosting", keyUrl: "https://api.together.ai/settings/api-keys" },
  { id: "fireworks", name: "Fireworks AI", baseUrl: "https://api.fireworks.ai/inference/v1", category: "hosting", keyUrl: "https://fireworks.ai/account/api-keys" },
  { id: "deepinfra", name: "DeepInfra", baseUrl: "https://api.deepinfra.com/v1/openai", category: "hosting", keyUrl: "https://deepinfra.com/dash/api_keys" },
  { id: "hyperbolic", name: "Hyperbolic", baseUrl: "https://api.hyperbolic.xyz/v1", category: "hosting", keyUrl: "https://app.hyperbolic.xyz/settings" },
  { id: "novita", name: "Novita AI", baseUrl: "https://api.novita.ai/v3/openai", category: "hosting", keyUrl: "https://novita.ai/settings/key-management" },
  { id: "nebius", name: "Nebius AI Studio", baseUrl: "https://api.studio.nebius.com/v1", category: "hosting", keyUrl: "https://studio.nebius.com/settings/api-keys" },
  { id: "chutes", name: "Chutes", baseUrl: "https://llm.chutes.ai/v1", category: "hosting", keyUrl: "https://chutes.ai/app/api" },
  { id: "baseten", name: "Baseten", baseUrl: "https://inference.baseten.co/v1", category: "hosting", keyUrl: "https://app.baseten.co/settings/api_keys" },
  { id: "parasail", name: "Parasail", baseUrl: "https://api.parasail.io/v1", category: "hosting", keyUrl: "https://www.saas.parasail.io/keys" },
  { id: "friendli", name: "FriendliAI", baseUrl: "https://api.friendli.ai/serverless/v1", category: "hosting", keyUrl: "https://friendli.ai/suite/setting/tokens" },
  { id: "nscale", name: "Nscale", baseUrl: "https://inference.api.nscale.com/v1", category: "hosting", keyUrl: "https://console.nscale.com" },
  { id: "nvidia", name: "NVIDIA NIM", baseUrl: "https://integrate.api.nvidia.com/v1", category: "hosting", keyUrl: "https://build.nvidia.com/settings/api-keys" },
  { id: "huggingface", name: "Hugging Face", baseUrl: "https://router.huggingface.co/v1", category: "hosting", keyUrl: "https://huggingface.co/settings/tokens" },
  { id: "github-models", name: "GitHub Models", baseUrl: "https://models.github.ai/inference", category: "hosting", keyUrl: "https://github.com/settings/personal-access-tokens" },
  { id: "venice", name: "Venice AI", baseUrl: "https://api.venice.ai/api/v1", category: "hosting", keyUrl: "https://venice.ai/settings/api" },
  // Gateways
  { id: "vercel-gateway", name: "Vercel AI Gateway", baseUrl: "https://ai-gateway.vercel.sh/v1", category: "gateway", keyUrl: "https://vercel.com/docs/ai-gateway" },
  { id: "requesty", name: "Requesty", baseUrl: "https://router.requesty.ai/v1", category: "gateway", keyUrl: "https://app.requesty.ai/api-keys" },
  { id: "portkey", name: "Portkey", baseUrl: "https://api.portkey.ai/v1", category: "gateway", keyUrl: "https://app.portkey.ai/api-keys" },
  { id: "aihubmix", name: "AIHubMix", baseUrl: "https://aihubmix.com/v1", category: "gateway", keyUrl: "https://aihubmix.com/token" },
  { id: "poe", name: "Poe", baseUrl: "https://api.poe.com/v1", category: "gateway", keyUrl: "https://poe.com/api_key" },
  { id: "opencode-zen", name: "OpenCode Zen", baseUrl: "https://opencode.ai/zen/v1", category: "gateway", keyUrl: "https://opencode.ai/auth" },
  // Regional
  { id: "dashscope", name: "Alibaba Qwen (DashScope)", baseUrl: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1", category: "regional", keyUrl: "https://bailian.console.alibabacloud.com" },
  { id: "qianfan", name: "Baidu Qianfan", baseUrl: "https://qianfan.baidubce.com/v2", category: "regional", keyUrl: "https://console.bce.baidu.com/qianfan" },
  { id: "hunyuan", name: "Tencent Hunyuan", baseUrl: "https://api.hunyuan.cloud.tencent.com/v1", category: "regional", keyUrl: "https://console.cloud.tencent.com/hunyuan/api-key" },
  { id: "volcengine", name: "ByteDance Doubao (Ark)", baseUrl: "https://ark.cn-beijing.volces.com/api/v3", category: "regional", keyUrl: "https://console.volcengine.com/ark" },
  { id: "siliconflow", name: "SiliconFlow", baseUrl: "https://api.siliconflow.com/v1", category: "regional", keyUrl: "https://cloud.siliconflow.com/account/ak" },
  { id: "stepfun", name: "StepFun", baseUrl: "https://api.stepfun.com/v1", category: "regional", keyUrl: "https://platform.stepfun.com" },
  { id: "baichuan", name: "Baichuan", baseUrl: "https://api.baichuan-ai.com/v1", category: "regional", keyUrl: "https://platform.baichuan-ai.com" },
  { id: "sarvam", name: "Sarvam AI (India)", baseUrl: "https://api.sarvam.ai/v1", category: "regional", keyUrl: "https://dashboard.sarvam.ai" },
  { id: "scaleway", name: "Scaleway (Europe)", baseUrl: "https://api.scaleway.ai/v1", category: "regional", keyUrl: "https://console.scaleway.com/iam/api-keys" },
  { id: "ovhcloud", name: "OVHcloud (Europe)", baseUrl: "https://oai.endpoints.kepler.ai.cloud.ovh.net/v1", category: "regional", keyUrl: "https://endpoints.ai.cloud.ovh.net" },
  // Big clouds: the address depends on your account
  { id: "azure-openai", name: "Azure OpenAI", baseUrl: "https://{RESOURCE}.openai.azure.com/openai/v1", category: "cloud", keyUrl: "https://portal.azure.com" },
  { id: "bedrock", name: "Amazon Bedrock", baseUrl: "https://bedrock-runtime.{REGION}.amazonaws.com/openai/v1", category: "cloud", keyUrl: "https://console.aws.amazon.com/bedrock" },
  { id: "cloudflare", name: "Cloudflare Workers AI", baseUrl: "https://api.cloudflare.com/client/v4/accounts/{ACCOUNT_ID}/ai/v1", category: "cloud", keyUrl: "https://dash.cloudflare.com/profile/api-tokens" },
  { id: "databricks", name: "Databricks", baseUrl: "https://{WORKSPACE}.cloud.databricks.com/serving-endpoints", category: "cloud", keyUrl: "https://docs.databricks.com/en/dev-tools/auth/pat.html" },
  // On your own machine
  { id: "lmstudio", name: "LM Studio", baseUrl: "http://127.0.0.1:1234/v1", category: "local", local: true },
  { id: "llama.cpp", name: "llama.cpp server", baseUrl: "http://127.0.0.1:8080/v1", category: "local", local: true },
  { id: "vllm", name: "vLLM", baseUrl: "http://127.0.0.1:8000/v1", category: "local", local: true },
  { id: "jan", name: "Jan", baseUrl: "http://127.0.0.1:1337/v1", category: "local", local: true },
  { id: "litellm", name: "LiteLLM proxy", baseUrl: "http://127.0.0.1:4000/v1", category: "local", local: true },
  { id: "text-generation-webui", name: "text-generation-webui", baseUrl: "http://127.0.0.1:5000/v1", category: "local", local: true },
  { id: "koboldcpp", name: "KoboldCpp", baseUrl: "http://127.0.0.1:5001/v1", category: "local", local: true },
  { id: "gpt4all", name: "GPT4All", baseUrl: "http://127.0.0.1:4891/v1", category: "local", local: true },
];

/** The `{NAME}` parts of a URL that the user has to fill in. */
export function urlPlaceholders(baseUrl: string): string[] {
  return [...baseUrl.matchAll(/\{([A-Z_]+)\}/g)].map((m) => m[1] as string);
}
