import { defineStore } from 'pinia'
import { createBtwSession, disposeBtwSession } from '../pages/chat/btwRequest'
import { useBtw } from '../pages/chat/btwState'
import { useChatStoreUnscoped } from './chat'

export const useBtwStore = defineStore('btw', () => {
  const chat = useChatStoreUnscoped()
  return useBtw({
    createSession: createBtwSession,
    disposeSession: disposeBtwSession,
    retainSession: (childSessionId) => chat.retainSession(childSessionId),
    refreshMessages: async (childSessionId) => {
      await chat.refreshMessages(childSessionId, { silent: true })
    },
    sendMessage: async (childSessionId, text) => {
      await chat.sendMessage(childSessionId, { text })
    },
    abortSession: async (childSessionId) => {
      await chat.abortSession(childSessionId)
    },
    clearTranscriptCache: () => {
      // Releasing retainSession lets the transcript LRU evict the disposed child naturally
      // without wiping the parent session's cached messages.
    },
  })
})
