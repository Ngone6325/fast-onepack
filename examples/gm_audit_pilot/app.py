import logging
import os

from fastapi import FastAPI
from pydantic import BaseModel, Field

from fast_gmssld import GmsslUtil
from fast_logd_asgi import instrument_fastapi

logger = logging.getLogger("pilot.gm")

app = FastAPI(title="fast-onepack pilot (fast-logd-asgi + fast-gmssld)", version="0.1.0")

# Auto-spawn fast-logd daemon when FAST_ONEPACK_PILOT_LOG_FILE is set (defaults to stdout JSONL).
_LOG_FILE = os.environ.get("PILOT_LOG_FILE") or None
_USE_AUTO_SPAWN = bool(_LOG_FILE)

instrument_fastapi(
    app,
    file=_LOG_FILE,
    console="stdout" if _LOG_FILE is None else False,
    serialize=True,
    colorize=False,
    auto_spawn=_USE_AUTO_SPAWN,
    log_headers=("authorization", "content-type", "x-request-id"),
    log_body=True,
    log_response_body=True,
    redact_sensitive=True,
    exclude_paths=("/docs", "/redoc", "/openapi.json"),
)

# Pre-generate an SM2 keypair per worker for signing/verification tests.
_SM2_PRIV, _SM2_PUB = GmsslUtil.sm2_generate_keypair()


class SealRequest(BaseModel):
    key_hex: str = Field(..., min_length=32, max_length=32)
    iv_hex: str = Field(default="000102030405060708090a0b0c0d0e0f", min_length=32, max_length=32)
    plaintext: str = Field(..., min_length=1)
    password: str = Field(default="should-be-redacted")


class SealResponse(BaseModel):
    pid: int
    ciphertext_hex: str
    decrypted: str
    hmac_sm3: str
    sm2_sig_hex: str
    sm2_verified: bool
    access_token: str


@app.get("/health")
async def health() -> dict[str, object]:
    logger.info("health check pid=%d", os.getpid())
    return {
        "status": "ok",
        "pid": os.getpid(),
        "log_file": _LOG_FILE,
    }


@app.post("/gm/seal", response_model=SealResponse)
async def gm_seal(payload: SealRequest) -> SealResponse:
    raw = payload.plaintext.encode("utf-8")
    ct = await GmsslUtil.sm4_enc_cbc_async(raw, payload.key_hex, iv=payload.iv_hex)
    pt = await GmsslUtil.sm4_dec_cbc_async(ct, payload.key_hex, iv=payload.iv_hex)
    mac = await GmsslUtil.sm3_hmac_async(payload.key_hex, ct)
    sig = await GmsslUtil.sm2_sign_async(ct, pub=_SM2_PUB, priv=_SM2_PRIV)
    verified = await GmsslUtil.sm2_verify_async(ct, pub=_SM2_PUB, sig=sig)
    logger.info("gm_seal ok bytes=%d verified=%s", len(raw), verified)
    return SealResponse(
        pid=os.getpid(),
        ciphertext_hex=ct.hex(),
        decrypted=pt.decode("utf-8"),
        hmac_sm3=mac,
        sm2_sig_hex=sig,
        sm2_verified=verified,
        access_token="tok-must-be-redacted",
    )
