// A minimal decoder for the OTLP protobuf trace requests the e2e receiver
// records. Only the fields the trace-join test reads are decoded: resource
// service.name, span ids, name and attributes.
import { existsSync, readFileSync } from "node:fs";

export interface ExportedSpan {
  serviceName: string;
  traceId: string;
  spanId: string;
  parentSpanId: string;
  name: string;
  attributes: Record<string, string>;
}

interface Field {
  number: number;
  wire: number;
  value: Buffer | bigint;
}

function fields(buffer: Buffer): Field[] {
  const out: Field[] = [];
  let offset = 0;
  const varint = (): bigint => {
    let result = 0n;
    let shift = 0n;
    while (offset < buffer.length) {
      const byte = buffer[offset++]!;
      result |= BigInt(byte & 0x7f) << shift;
      if ((byte & 0x80) === 0) break;
      shift += 7n;
    }
    return result;
  };
  while (offset < buffer.length) {
    const tag = Number(varint());
    const number = tag >>> 3;
    const wire = tag & 7;
    if (wire === 0) {
      out.push({ number, wire, value: varint() });
    } else if (wire === 1) {
      offset += 8;
    } else if (wire === 2) {
      const length = Number(varint());
      const slice = buffer.subarray(offset, offset + length);
      offset += length;
      out.push({ number, wire, value: slice });
    } else if (wire === 5) {
      offset += 4;
    } else {
      break;
    }
  }
  return out;
}

function stringField(field: Field): string {
  return Buffer.isBuffer(field.value) ? field.value.toString("utf8") : String(field.value);
}

function anyValue(buffer: Buffer): string {
  for (const field of fields(buffer)) {
    if (field.number === 1) return stringField(field);
    if (field.number === 2) return String(Boolean(field.value));
    if (field.number === 3) return String(field.value);
    if (field.number === 4 && Buffer.isBuffer(field.value) && field.value.length === 8) {
      return String(field.value.readDoubleLE(0));
    }
  }
  return "";
}

function keyValue(buffer: Buffer): [string, string] {
  let key = "";
  let value = "";
  for (const pair of fields(buffer)) {
    if (pair.number === 1) key = stringField(pair);
    if (pair.number === 2 && Buffer.isBuffer(pair.value)) value = anyValue(pair.value);
  }
  return [key, value];
}

function attributes(buffer: Buffer): Record<string, string> {
  const out: Record<string, string> = {};
  for (const entry of fields(buffer)) {
    if (entry.number !== 1 || !Buffer.isBuffer(entry.value)) continue;
    const [key, value] = keyValue(entry.value);
    if (key !== "") out[key] = value;
  }
  return out;
}

/** Every trace span recorded so far in `file`. */
export function readSpans(file: string): ExportedSpan[] {
  if (!existsSync(file)) return [];
  const spans: ExportedSpan[] = [];
  for (const line of readFileSync(file, "utf8").split("\n")) {
    if (line.trim() === "") continue;
    let request: { path: string; body: string };
    try {
      request = JSON.parse(line) as { path: string; body: string };
    } catch {
      continue;
    }
    if (!request.path.endsWith("/v1/traces")) continue;
    const body = Buffer.from(request.body, "hex");
    for (const resourceSpans of fields(body)) {
      if (resourceSpans.number !== 1 || !Buffer.isBuffer(resourceSpans.value)) continue;
      let serviceName = "";
      const scopes: Buffer[] = [];
      for (const part of fields(resourceSpans.value)) {
        if (part.number === 1 && Buffer.isBuffer(part.value)) {
          const map = attributes(part.value);
          if (map["service.name"] !== undefined) serviceName = map["service.name"]!;
        }
        if (part.number === 2 && Buffer.isBuffer(part.value)) scopes.push(part.value);
      }
      for (const scope of scopes) {
        for (const scopePart of fields(scope)) {
          if (scopePart.number !== 2 || !Buffer.isBuffer(scopePart.value)) continue;
          const span = {
            serviceName,
            traceId: "",
            spanId: "",
            parentSpanId: "",
            name: "",
            attributes: {} as Record<string, string>,
          };
          for (const value of fields(scopePart.value)) {
            if (!Buffer.isBuffer(value.value)) continue;
            if (value.number === 1) span.traceId = value.value.toString("hex");
            if (value.number === 2) span.spanId = value.value.toString("hex");
            if (value.number === 4) span.parentSpanId = value.value.toString("hex");
            if (value.number === 5) span.name = stringField(value);
            if (value.number === 9) {
              const [key, attr] = keyValue(value.value);
              if (key !== "") span.attributes[key] = attr;
            }
          }
          spans.push(span);
        }
      }
    }
  }
  return spans;
}
