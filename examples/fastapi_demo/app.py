import os
from typing import Optional

from fastapi import FastAPI, HTTPException
from pydantic import BaseModel, Field

app = FastAPI(title="fast-onepack demo", version="0.1.0")


class ItemIn(BaseModel):
    name: str = Field(..., min_length=1, max_length=64)
    price: float = Field(..., gt=0)
    tags: list[str] = Field(default_factory=list)
    note: Optional[str] = None


class ItemOut(ItemIn):
    id: int


_ITEMS: dict[int, ItemOut] = {}


@app.get("/health")
async def health() -> dict[str, object]:
    return {"status": "ok", "bundler": "fast-onepack", "pid": os.getpid()}


@app.post("/items", response_model=ItemOut)
async def create_item(payload: ItemIn) -> ItemOut:
    item_id = len(_ITEMS) + 1
    item = ItemOut(id=item_id, **payload.model_dump())
    _ITEMS[item_id] = item
    return item


@app.get("/items/{item_id}", response_model=ItemOut)
async def get_item(item_id: int) -> ItemOut:
    item = _ITEMS.get(item_id)
    if item is None:
        raise HTTPException(status_code=404, detail="item not found")
    return item
