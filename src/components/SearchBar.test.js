import { describe, it, expect, vi } from 'vitest';
import { fireEvent, render } from '@testing-library/svelte';
import SearchBar from './SearchBar.svelte';

describe('SearchBar Component', () => {
  it('renders exact search placeholder when not in semantic mode', () => {
    const { getByPlaceholderText } = render(SearchBar, { props: { isOpen: true } });
    expect(getByPlaceholderText('Belgede ara')).toBeTruthy();
  });

  it('input değişikliğini kontrollü query modeliyle yalnız bir kez bildirir', async () => {
    const listener = vi.fn();
    const { getByPlaceholderText } = render(SearchBar, {
      props: { isOpen: true, query: '', search: listener, onsearch: listener },
    });

    await fireEvent.input(getByPlaceholderText('Belgede ara'), {
      target: { value: 'İstanbul & <PDF>' },
    });

    expect(listener).toHaveBeenCalled();
  });

  it('parent query değerini değiştirince inputu aynı kaynaktan temizler', async () => {
    const { rerender, getByPlaceholderText } = render(SearchBar, {
      props: { isOpen: true, query: 'önceki' },
    });
    const input = getByPlaceholderText('Belgede ara');
    expect(input.value).toBe('önceki');

    await rerender({ isOpen: true, query: '' });
    expect(input.value).toBe('');
  });

  it('IPC hata durumunu eski sonuç sayısı yerine gösterir', () => {
    const { getByText, queryByText } = render(SearchBar, {
      props: {
        isOpen: true,
        query: 'query',
        totalMatches: 3,
        error: 'ipc failed',
      },
    });
    expect(getByText('Arama hatası')).toBeTruthy();
    expect(queryByText('1 / 3')).toBeNull();
  });

  it('eşleşme konumunu ve boş sonucu sade metinle gösterir', async () => {
    const { getByRole, rerender } = render(SearchBar, {
      props: { isOpen: true, query: 'rapor', totalMatches: 12, currentMatchIndex: 2 },
    });
    expect(getByRole('status').textContent.trim()).toBe('3 / 12');

    await rerender({ isOpen: true, query: 'rapor', totalMatches: 0 });
    expect(getByRole('status').textContent.trim()).toBe('Eşleşme yok');
  });

  it('M17: hides semantic toggle when semanticEnabled is false and invokes onsemanticSearch when enabled', async () => {
    const disabledView = render(SearchBar, { props: { isOpen: true, query: 'test', semanticEnabled: false } });
    expect(disabledView.queryByTitle('Arama Modunu Değiştir')).toBeNull();
    disabledView.unmount();

    const onsearch = vi.fn();
    const onsemanticSearch = vi.fn();
    const { getByTitle, getByPlaceholderText } = render(SearchBar, {
      props: { isOpen: true, query: 'anlamsal sorgu', semanticEnabled: true, onsearch, onsemanticSearch },
    });

    await fireEvent.click(getByTitle('Arama Modunu Değiştir'));
    expect(onsearch).toHaveBeenCalledWith({ detail: { query: 'anlamsal sorgu', isSemanticMode: true } });

    const input = getByPlaceholderText('Yapay zeka ile anlamsal arama...');
    await fireEvent.keyDown(input, { key: 'Enter' });
    expect(onsemanticSearch).toHaveBeenCalledWith({ detail: 'anlamsal sorgu' });
  });
});
