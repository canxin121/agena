import type { JsonObject, JsonValue } from '../types/json'

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function decodeFields(fields: unknown): JsonObject | undefined {
  if (!Array.isArray(fields)) return undefined
  const entries: [string, JsonValue][] = []
  for (const field of fields) {
    if (!record(field) || Object.keys(field).length !== 2 || typeof field.name !== 'string') return undefined
    const value = decodeStructuredValue(field.value)
    if (value === undefined) return undefined
    entries.push([field.name, value])
  }
  return Object.fromEntries(entries)
}

function decodeStructuredValue(wire: unknown): JsonValue | undefined {
  if (!record(wire)) return undefined
  const size = Object.keys(wire).length
  if (wire.kind === 'null' && size === 1) return null
  if (size !== 2) return undefined
  switch (wire.kind) {
    case 'text':
    case 'number': // Decimal text preserves the precision on the wire.
      return typeof wire.value === 'string' ? wire.value : undefined
    case 'integer':
      return typeof wire.value === 'number' && Number.isInteger(wire.value) ? wire.value : undefined
    case 'boolean':
      return typeof wire.value === 'boolean' ? wire.value : undefined
    case 'array': {
      if (!Array.isArray(wire.items)) return undefined
      const items = wire.items.map(decodeStructuredValue)
      return items.includes(undefined) ? undefined : items
    }
    case 'object':
      return decodeFields(wire.fields)
    default:
      return undefined
  }
}

/** Only call on a field whose wire type is StructuredObject. */
export function decodeStructuredObject(wire: unknown): JsonObject | undefined {
  if (!record(wire)) return undefined
  const keys = Object.keys(wire)
  if (!keys.length) return {}
  return keys.length === 1 && keys[0] === 'fields' ? decodeFields(wire.fields) : undefined
}

/** Read ordinary tool input and its historical JSON-string representation. */
export function toolInputRecord(value: unknown): JsonObject {
  let input = value
  if (typeof input === 'string') {
    try {
      input = JSON.parse(input)
    } catch {
      return {}
    }
  }
  return record(input) ? input : {}
}
