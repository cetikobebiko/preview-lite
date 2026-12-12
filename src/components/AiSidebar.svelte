<script>
  import { onDestroy, untrack } from "svelte";
  import ArrowUpIcon from "@lucide/svelte/icons/arrow-up";
  import SparklesIcon from "@lucide/svelte/icons/sparkles";
  import { Button } from "$lib/components/ui/button";
  import { Input } from "$lib/components/ui/input";
  import FeatureNotice from "./FeatureNotice.svelte";
  import { FeatureUnavailableError, guardFeatureAction } from "../featureActionGuard.js";
  import { getFeaturePresentation, getRuntimeFeatureContext } from "../featureRegistry.js";
  import { aiController } from "../services/app/aiController.js";
  import { aiState } from "../stores/aiState.svelte.js";

  let { sessionId = "", contentGeneration = 0 } = $props();
  const featureContext = getRuntimeFeatureContext();
  const featurePresentation = getFeaturePresentation("local_ai", featureContext);

  let messages = $state([]);
  let inputMessage = $state("");
  let errorMessage = $state("");
  let chatContainer = $state(null);
  let activeHandle = null;
  let scrollTimer = null;
  let lastSessionId = null;

  function formatError(error) {
    return error?.message || (typeof error === "string" ? error : String(error));
  }

  function clearScrollTimer() {
    if (scrollTimer !== null) {
      clearTimeout(scrollTimer);
      scrollTimer = null;
    }
  }

  function cancelActive() {
    if (activeHandle) {
      void activeHandle.cancel();
      activeHandle = null;
    }
  }

  $effect(() => {
    const currentSessionId = sessionId;
    if (lastSessionId !== null && lastSessionId !== currentSessionId) {
      untrack(() => {
        cancelActive();
        clearScrollTimer();
        messages = [];
        inputMessage = "";
        errorMessage = "";
      });
    }
    lastSessionId = currentSessionId;
  });

  onDestroy(() => {
    clearScrollTimer();
    cancelActive();
  });

  function scrollToBottom() {
    if (scrollTimer !== null) return;
    scrollTimer = setTimeout(() => {
      scrollTimer = null;
      if (chatContainer) chatContainer.scrollTop = chatContainer.scrollHeight;
    }, 50);
  }

  async function handleIndexDocument() {
    errorMessage = "";
    try {
      return await guardFeatureAction("local_ai", featureContext, performIndexDocument);
    } catch (error) {
      if (error instanceof FeatureUnavailableError) {
        errorMessage = error.presentation?.warning || error.message;
        return;
      }
      throw error;
    }
  }

  async function performIndexDocument() {
    const targetSessionId = sessionId;
    try {
      await aiController.buildSemanticIndex(targetSessionId, contentGeneration);
      if (sessionId !== targetSessionId) return;
      messages = [
        ...messages,
        {
          role: "assistant",
          content: "Belge başarıyla okundu ve yapay zeka hafızasına eklendi. Bana belge hakkında sorular sorabilirsiniz!",
        },
      ];
    } catch (e) {
      if (sessionId !== targetSessionId) return;
      errorMessage = `İndeksleme başarısız oldu: ${formatError(e)}. AI endpoint yapılandırmanızı veya Ollama servisini kontrol edin.`;
    }
  }

  async function handleSend() {
    errorMessage = "";
    try {
      return await guardFeatureAction("local_ai", featureContext, performSend);
    } catch (error) {
      if (error instanceof FeatureUnavailableError) {
        errorMessage = error.presentation?.warning || error.message;
        return;
      }
      throw error;
    }
  }

  async function performSend() {
    if (!inputMessage.trim() || aiState.isStreaming) return;

    const targetSessionId = sessionId;
    const userMsg = inputMessage;
    const history = messages
      .filter((m) => (m.role === "user" || m.role === "assistant") && typeof m.content === "string" && m.content.trim().length > 0)
      .map((m) => ({ role: m.role, content: m.content }));
    inputMessage = "";
    messages = [...messages, { role: "user", content: userMsg }];
    scrollToBottom();

    const assistantMsgIndex = messages.length;
    messages = [...messages, { role: "assistant", content: "" }];

    let handle = null;
    try {
      handle = aiController.startQueryDocumentRag(
        targetSessionId,
        contentGeneration,
        userMsg,
        history,
        (token) => {
          if (sessionId !== targetSessionId || !messages[assistantMsgIndex]) return;
          messages[assistantMsgIndex].content += token;
          messages = [...messages];
          scrollToBottom();
        },
      );
      activeHandle = handle;
      await handle.done;
    } catch (e) {
      if (sessionId !== targetSessionId || !messages[assistantMsgIndex]) return;
      if (e?.code === "AI_REQUEST_CANCELLED") {
        messages[assistantMsgIndex].content += " [İptal Edildi]";
      } else {
        messages[assistantMsgIndex].content = "Hata oluştu: " + formatError(e);
      }
    } finally {
      if (activeHandle === handle) {
        activeHandle = null;
      }
    }
  }

  function handleCancelRequest() {
    cancelActive();
  }
</script>

<div class="ai-sidebar">
  <div class="chat-container" bind:this={chatContainer}>
    <FeatureNotice featureId="local_ai" />
    {#if errorMessage}
      <div class="error-banner" role="alert">
        <span>{errorMessage}</span>
        <button type="button" class="dismiss-error" aria-label="Hatayı kapat" onclick={() => (errorMessage = "")}>×</button>
      </div>
    {/if}

    {#if messages.length === 0}
      <p class="privacy-warning">
        {aiState.modeLabel}: Belgeden çıkarılan metin parçaları ve embedding model adı ({aiState.embedModel}) yapılandırılan endpoint'e iletilir.
      </p>
    {:else}
      <p class="privacy-warning">
        {aiState.modeLabel}: Kullanıcı sorusu, getirilen belge bağlam parçaları, sınırlandırılmış sohbet geçmişi ve LLM model adı ({aiState.llmModel}) yapılandırılan endpoint'e iletilir; semantik erişim sırasında embedding modeli ({aiState.embedModel}) ile iletişim kurulabilir.
      </p>
    {/if}

    {#if errorMessage}
      <div class="error-banner" role="alert">
        <span>{errorMessage}</span>
        <button type="button" class="dismiss-error" aria-label="Hatayı kapat" onclick={() => (errorMessage = "")}>×</button>
      </div>
    {/if}

    {#if messages.length === 0}
      <div class="empty-state">
        <SparklesIcon class="size-8 text-muted-foreground" strokeWidth={1.5} />
        <h4>Belge ile Sohbet</h4>
        <p>Belgeyi indeksleyerek semantik arama ve özetleme özelliklerini başlatın.</p>
        <Button size="sm" onclick={handleIndexDocument} disabled={aiState.isIndexing || !featurePresentation.runnable}>
          {aiState.isIndexing ? "İndeksleniyor..." : "Endpoint’e Göndererek İndeksle"}
        </Button>
      </div>
    {/if}

    {#each messages as msg}
      <div class="message {msg.role}">
        <div class="msg-bubble">
          {msg.content}
        </div>
      </div>
    {/each}

    {#if aiState.isStreaming && messages[messages.length - 1]?.role === "user"}
      <div class="message assistant">
        <div class="msg-bubble thinking">Düşünüyor...</div>
      </div>
    {/if}
  </div>

  <div class="input-area">
    <Input
      type="text"
      bind:value={inputMessage}
      onkeydown={(e) => e.key === "Enter" && handleSend()}
      placeholder="Belge hakkında soru sorun..."
      class="h-8 text-[13px]"
      disabled={aiState.isStreaming || aiState.isIndexing || !featurePresentation.runnable}
    />
    {#if aiState.isStreaming}
      <Button variant="outline" size="sm" onclick={handleCancelRequest}>İptal Et</Button>
    {:else}
      <Button size="icon-sm" aria-label="Gönder" onclick={handleSend} disabled={!inputMessage.trim() || !featurePresentation.runnable}>
        <ArrowUpIcon />
      </Button>
    {/if}
  </div>
</div>

<style>
  .ai-sidebar {
    display: flex;
    flex-direction: column;
    height: 100%;
    color: var(--foreground);
  }

  .privacy-warning {
    margin: 0;
    padding: 8px 10px;
    border-radius: var(--radius);
    background: var(--warning);
    color: var(--warning-foreground);
    font-size: 11px;
    line-height: 1.4;
  }

  .error-banner {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 10px;
    border-radius: var(--radius);
    border: 1px solid color-mix(in srgb, var(--destructive) 35%, transparent);
    background: color-mix(in srgb, var(--destructive) 10%, transparent);
    color: var(--destructive);
    font-size: 12px;
    line-height: 1.4;
  }

  .dismiss-error {
    background: none;
    border: none;
    color: inherit;
    cursor: pointer;
    font-size: 14px;
    line-height: 1;
    padding: 0 2px;
  }

  .chat-container {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .empty-state {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    flex: 1;
    text-align: center;
    gap: 10px;
    padding: 16px 8px;
  }

  .empty-state h4 {
    font-size: 13px;
    font-weight: 600;
  }

  .empty-state p {
    color: var(--muted-foreground);
    font-size: 12px;
  }

  .message {
    display: flex;
    flex-direction: column;
    max-width: 85%;
  }
  .message.user {
    align-self: flex-end;
  }
  .message.assistant {
    align-self: flex-start;
  }

  .msg-bubble {
    padding: 8px 12px;
    border-radius: 16px;
    font-size: 13px;
    line-height: 1.4;
    white-space: pre-wrap;
  }
  .message.user .msg-bubble {
    background: var(--primary);
    color: var(--primary-foreground);
    border-bottom-right-radius: 4px;
  }
  .message.assistant .msg-bubble {
    background: var(--muted);
    color: var(--foreground);
    border-bottom-left-radius: 4px;
  }
  .thinking {
    font-style: italic;
    color: var(--muted-foreground);
  }

  .input-area {
    padding: 10px 12px;
    border-top: 1px solid var(--border);
    display: flex;
    align-items: center;
    gap: 6px;
  }
</style>
