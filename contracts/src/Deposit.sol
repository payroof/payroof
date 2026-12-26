// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.8.39;

/// The two ERC-20 functions a deposit uses.
interface IERC20 {
    function balanceOf(address account) external view returns (uint256);
    function transfer(address to, uint256 amount) external returns (bool);
}

uint256 constant MAX_DEPOSIT_FEE_BPS = 500;

/// Shared by the constructor and the factory: never quote an address that cannot be deployed.
function validateTerms(address merchant, address feeRecipient, uint256 feeBps) pure {
    if (merchant == address(0) || feeBps > MAX_DEPOSIT_FEE_BPS || (feeBps == 0) != (feeRecipient == address(0))) {
        revert Deposit.InvalidTerms();
    }
}

/// One lock per contract, released after every call (including within the same transaction).
abstract contract SweepGuard {
    bool private transient entered;

    error Reentered();

    modifier nonReentrant() {
        if (entered) revert Reentered();
        entered = true;
        _;
        entered = false;
    }
}

/// @title A payment address of one merchant
/// @notice Its CREATE2 address commits to the merchant, the fee recipient and the fee rate, because they are
/// constructor arguments and so part of the init code. None of them can change: there is no owner, no
/// upgrade and no setter. The contract is deployed by the first sweep and then stays, so it accepts plain
/// native transfers before (no code) and after (an empty `receive`, which fits in 2300 gas).
///
/// Invariant, per asset: available = balance - deferredFee. A fee is only ever taken from what is available, so an
/// amount is charged once, and a deferred fee can go to nobody but the fee recipient.
contract Deposit is SweepGuard {
    /// The highest fee a deposit can be created with: 5%.
    uint256 public constant MAX_FEE_BPS = MAX_DEPOSIT_FEE_BPS;
    uint256 private constant BPS = 10_000;
    /// Bound the automatic attempt, not the recipient's own claim transaction.
    uint256 private constant NATIVE_FEE_GAS = 50_000;
    uint256 private constant TOKEN_FEE_GAS = 200_000;

    address public immutable factory;
    address public immutable merchant;
    address public immutable feeRecipient;
    uint256 public immutable feeBps;

    /// Fees that were charged but could not be paid out yet. The zero address is the native coin.
    mapping(address asset => uint256) public deferredFee;

    error NotFactory();
    error NotSelf();
    error InvalidTerms();
    error MerchantPaymentFailed();
    error FeePaymentFailed();

    modifier onlyFactory() {
        if (msg.sender != factory) revert NotFactory();
        _;
    }

    constructor(address merchant_, address feeRecipient_, uint256 feeBps_) {
        validateTerms(merchant_, feeRecipient_, feeBps_);
        factory = msg.sender;
        merchant = merchant_;
        feeRecipient = feeRecipient_;
        feeBps = feeBps_;
    }

    receive() external payable {}

    /// What a sweep of `asset` would distribute now: the balance without fees that are already owed.
    function available(address asset) public view returns (uint256) {
        uint256 balance = _balance(asset);
        uint256 owed = deferredFee[asset];
        return balance > owed ? balance - owed : 0;
    }

    /// Pays everything available to the merchant, minus the fee. A fee that cannot be paid is deferred
    /// and never holds the merchant's money back.
    /// @return net sent to the merchant, @return fee charged, @return feePaid whether the fee was paid now
    function sweep(address asset) external onlyFactory nonReentrant returns (uint256 net, uint256 fee, bool feePaid) {
        uint256 amount = available(asset);
        if (amount == 0) return (0, 0, true);
        // The second term recovers the remainder: exact floor(amount * rate / BPS) without overflow.
        // forge-lint: disable-next-line(divide-before-multiply)
        fee = (amount / BPS) * feeBps + (amount % BPS) * feeBps / BPS;
        net = amount - fee;
        // Owed before any external call, so nothing can see it as available.
        if (fee != 0) deferredFee[asset] += fee;
        if (!_send(asset, merchant, net)) revert MerchantPaymentFailed();
        if (fee == 0) return (net, 0, true);

        // Isolate the fee leg: even a token that updates balances and then returns false must
        // roll back that transfer, not leave a second, unbacked claim on the next payment.
        uint256 limit = asset == address(0) ? NATIVE_FEE_GAS : TOKEN_FEE_GAS;
        try this.payFee{gas: limit}(asset, fee) {
            feePaid = true;
        } catch {
            feePaid = false;
        }
    }

    /// Only the locked sweep above may open this rollback frame.
    function payFee(address asset, uint256 amount) external {
        if (msg.sender != address(this)) revert NotSelf();
        _payFee(asset, amount);
    }

    /// Pays the deferred fee of `asset` to the fee recipient, or reverts.
    function claimFee(address asset) external onlyFactory nonReentrant returns (uint256 amount) {
        amount = deferredFee[asset];
        if (amount != 0) _payFee(asset, amount);
    }

    function _payFee(address asset, uint256 amount) private {
        deferredFee[asset] -= amount;
        if (!_send(asset, feeRecipient, amount)) revert FeePaymentFailed();
    }

    function _balance(address asset) private view returns (uint256) {
        return asset == address(0) ? address(this).balance : IERC20(asset).balanceOf(address(this));
    }

    /// Sends the native coin or a token. Accepts tokens that return nothing (USDT) and refuses an address without code. At
    /// most one word of return data is copied, so the callee cannot make the caller pay for a huge one.
    function _send(address asset, address to, uint256 amount) private returns (bool ok) {
        if (asset == address(0)) {
            assembly ("memory-safe") {
                ok := call(gas(), to, amount, 0, 0, 0, 0)
            }
            return ok;
        }
        uint256 before = _balance(asset);
        if (before < amount) return false;
        bytes memory data = abi.encodeCall(IERC20.transfer, (to, amount));
        assembly ("memory-safe") {
            ok := call(gas(), asset, 0, add(data, 32), mload(data), 0, 32)
            switch returndatasize()
            case 0 { ok := and(ok, gt(extcodesize(asset), 0)) }
            default { ok := and(ok, and(gt(returndatasize(), 31), eq(mload(0), 1))) }
        }
        // A transfer tax may reduce what arrives, but a no-op or an extra sender debit
        // must not let us charge the same money twice or consume an older deferred fee.
        return ok && _balance(asset) == before - amount;
    }
}
