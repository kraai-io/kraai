import json
from itertools import count

from fixture_tools import declared_tools


type Frames = tuple[list[bytes], list[bytes], list[bytes]]
type Tool = tuple[str, dict]


def _json(value: dict) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def _event(kind: str, **fields) -> bytes:
    data = _json({"type": kind, **fields})
    return f"event: {kind}\ndata: {data}\n\n".encode()


def frames(
    request: dict, reply_id: str, chunks: list[str], tool: Tool | None = None
) -> Frames:
    if tool is not None and chunks:
        raise ValueError("A tool reply cannot include text chunks")
    if "messages" in request:
        return _messages(request["model"], reply_id, chunks, tool)
    if "input" in request:
        return _responses(request, reply_id, chunks, tool)
    raise ValueError("Expected messages or input")


def _responses(request: dict, reply_id: str, chunks: list[str], tool: Tool | None) -> Frames:
    sequence = count()

    def event(kind, **fields):
        return _event(f"response.{kind}", sequence_number=next(sequence), **fields)

    response = {
        "id": f"resp_{reply_id}",
        "object": "response",
        "created_at": 1700000000,
        "model": request["model"],
        "status": "in_progress",
        "error": None,
        "incomplete_details": None,
        "output": [],
        "usage": None,
    }
    preamble = [
        event("created", response=response),
        event("in_progress", response=response),
    ]

    def start_item(item):
        preamble.append(event("output_item.added", output_index=0, item=item))
        return {"item_id": item["id"], "output_index": 0}

    if tool is None:
        item = {
            "id": f"msg_{reply_id}",
            "type": "message",
            "role": "assistant",
            "status": "in_progress",
            "content": [],
        }
        index = start_item(item)
        index["content_index"] = 0
        part = {"type": "output_text", "text": "", "annotations": [], "logprobs": []}
        preamble.append(event("content_part.added", **index, part=part))
        deltas = [
            event("output_text.delta", **index, delta=chunk, logprobs=[])
            for chunk in chunks
        ]
        part["text"] = "".join(chunks)
        item["content"] = [part]
        end = [
            event("output_text.done", **index, text=part["text"], logprobs=[]),
            event("content_part.done", **index, part=part),
        ]
    else:
        name, args = tool
        custom = any(
            spec.get("type") == "custom" and spec.get("name") == name
            for spec in declared_tools(request)
        )
        field = "input" if custom else "arguments"
        item = {
            "id": f"ctc_{reply_id}" if custom else f"fc_{reply_id}",
            "type": "custom_tool_call" if custom else "function_call",
            "name": name,
            "call_id": f"call_{reply_id}",
            "status": "in_progress",
            field: "",
        }
        index = start_item(item)
        value = args["input"] if custom else _json(args)
        item[field] = value
        kind = f"{item['type']}_{field}"
        deltas = []
        end = [
            event(f"{kind}.delta", **index, delta=value),
            event(f"{kind}.done", **index, name=name, **{field: value}),
        ]
    item["status"] = "completed"
    response.update(
        status="completed",
        output=[item],
        usage={
            "input_tokens": 100,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 10,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 110,
        },
    )
    end.append(event("output_item.done", output_index=0, item=item))
    end.append(event("completed", response=response))
    return preamble, deltas, end


def _messages(model: str, reply_id: str, chunks: list[str], tool: Tool | None) -> Frames:
    message = {
        "id": f"msg_{reply_id}",
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [],
        "stop_reason": None,
        "stop_sequence": None,
        "usage": {
            "input_tokens": 100,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "output_tokens": 0,
        },
    }
    preamble = [_event("message_start", message=message)]
    end = []
    if tool is None:
        block = {"type": "text", "text": ""}
        deltas = [
            _event("content_block_delta", index=0, delta={"type": "text_delta", "text": chunk})
            for chunk in chunks
        ]
        message["content"] = [{**block, "text": "".join(chunks)}]
        message["stop_reason"] = "end_turn"
    else:
        name, args = tool
        block = {"type": "tool_use", "id": f"toolu_{reply_id}", "name": name, "input": {}}
        deltas = []
        delta = {"type": "input_json_delta", "partial_json": _json(args)}
        end.append(_event("content_block_delta", index=0, delta=delta))
        message["content"] = [{**block, "input": args}]
        message["stop_reason"] = "tool_use"
    preamble.append(_event("content_block_start", index=0, content_block=block))
    message["usage"]["output_tokens"] = 10
    end.extend([
        _event("content_block_stop", index=0),
        _event(
            "message_delta",
            delta={"stop_reason": message["stop_reason"], "stop_sequence": None},
            usage={"output_tokens": 10},
        ),
        _event("message_stop", message=message),
    ])
    return preamble, deltas, end
