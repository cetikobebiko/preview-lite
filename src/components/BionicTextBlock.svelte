<script>
  import { BIONIC_EMPTY_MESSAGE, toBionicLines } from "../utils/bionicText.js";

  let {
    text = "",
    emptyMessage = BIONIC_EMPTY_MESSAGE,
    testId = "bionic-text",
    accessibleTestId = "bionic-accessible-text",
  } = $props();

  const bionicLines = $derived(toBionicLines(text));
  const hasText = $derived(bionicLines.length > 0);
</script>

{#if hasText}
  <div class="sr-only select-none" data-testid={accessibleTestId}>{text}</div>
{/if}
<div
  class="bionic-text-content text-[15px] leading-7"
  aria-hidden={hasText ? "true" : undefined}
  data-testid={testId}
>{#if !hasText}{emptyMessage}{:else}{#each bionicLines as words, lineIndex}{#if lineIndex > 0}<br />{/if}{#each words as word, wordIndex}{#if wordIndex > 0}{" "}{/if}<b>{word.bold}</b>{word.rest}{/each}{/each}{/if}</div>
