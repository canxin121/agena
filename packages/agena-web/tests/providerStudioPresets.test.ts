import { expect, test } from 'bun:test'
import {
  DEFAULT_PROTOCOL_PATHS,
  previewAdapterRequestUrl,
  sortAdapterIds,
  suggestProviderIdFromUrl,
} from '../src/components/settings/providerStudioPresets'

test('suggestProviderIdFromUrl extracts clean provider slugs from API URLs', () => {
  expect(suggestProviderIdFromUrl('https://api.deepseek.com/v1')).toBe('deepseek')
  expect(suggestProviderIdFromUrl('https://openrouter.ai/api/v1')).toBe('openrouter')
  expect(suggestProviderIdFromUrl('https://llm.my-company.co.uk/v1')).toBe('my-company')
  expect(suggestProviderIdFromUrl('http://127.0.0.1:11434')).toBe('ollama')
  expect(suggestProviderIdFromUrl('http://localhost:8000/v1')).toBe('local-api')
  expect(suggestProviderIdFromUrl('http://localhost')).toBe('local-api')
  expect(suggestProviderIdFromUrl('not-a-url')).toBe('')
})

test('previewAdapterRequestUrl deduplicates protocol paths like the backend protocol_base', () => {
  expect(
    previewAdapterRequestUrl('https://api.openai.com', DEFAULT_PROTOCOL_PATHS, 'openai_chat_completions'),
  ).toBe('https://api.openai.com/v1/chat/completions')
  expect(
    previewAdapterRequestUrl('https://api.openai.com/v1', DEFAULT_PROTOCOL_PATHS, 'openai_chat_completions'),
  ).toBe('https://api.openai.com/v1/chat/completions')
  expect(
    previewAdapterRequestUrl('https://openrouter.ai/api/v1/', DEFAULT_PROTOCOL_PATHS, 'openai_chat_completions'),
  ).toBe('https://openrouter.ai/api/v1/chat/completions')
  expect(
    previewAdapterRequestUrl('https://api.anthropic.com', DEFAULT_PROTOCOL_PATHS, 'anthropic'),
  ).toBe('https://api.anthropic.com/v1/messages')
  expect(
    previewAdapterRequestUrl('https://generativelanguage.googleapis.com', DEFAULT_PROTOCOL_PATHS, 'gemini'),
  ).toBe('https://generativelanguage.googleapis.com/v1beta/models')
  expect(
    previewAdapterRequestUrl('http://127.0.0.1:11434', DEFAULT_PROTOCOL_PATHS, 'ollama'),
  ).toBe('http://127.0.0.1:11434/api/chat')
})

test('sortAdapterIds places common custom API protocols first', () => {
  expect(sortAdapterIds(['sap_ai_core', 'anthropic', 'openai_chat_completions', 'ollama'])).toEqual([
    'openai_chat_completions',
    'anthropic',
    'ollama',
    'sap_ai_core',
  ])
})
