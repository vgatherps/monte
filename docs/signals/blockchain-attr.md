# Blockchain

`Blockchain(instrument)` reads blockchain metadata from book updates for one
instrument. It has four outputs:

| Output | Type | Meaning |
| --- | --- | --- |
| `block_number` | integer | Block containing the update |
| `transaction_index` | integer | Transaction position in that block |
| `log_index` | integer | Log position in that block |
| `transaction_hash` | text | Hash of the transaction |

Each output starts invalid and stays invalid whenever the feed lacks that
attribute. The outputs hold their values between book updates.
Sample the three integer outputs directly to keep their exact values.
Python inserts `ToNumber` when you use one in arithmetic.

## Python Usage

```python
from monte.signals import Blockchain

chain = Blockchain("KURU2.MONUSDC")
block_num = chain.block_number
tx_hash = chain.transaction_hash
```

The older `BlockchainAttr(instrument, attr)` call still works with
`"BlockNumber"`, `"TransactionIndex"`, `"LogIndex"` and `"TransactionHash"`.

## Related Signals

- [`MarketDataCounts`](market-data-counter.md): counts packets and updates for
  an instrument.
- [`Now`](now.md): timestamp of the packet or clock event being applied.
