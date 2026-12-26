// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.8.34;

/// The two ERC-20 functions a deposit uses.
interface IERC20 {
    function balanceOf(address account) external view returns (uint256);
    function transfer(address to, uint256 amount) external returns (bool);
}

/// @title A payment address of one merchant
/// @notice Its CREATE2 address commits to the merchant, the fee recipient and the fee rate, because they are
/// constructor arguments and so part of the init code. None of them can change: there is no owner, no
/// upgrade and no setter. The contract is deployed by the first sweep and then stays, so it accepts plain
/// native transfers before (no code) and after (an empty `receive`, which fits in 2300 gas).
///
/// Invariant, per asset: available = balance - deferredFee. A fee is only ever taken from what is available, so an
/// amount is charged once, and a deferred fee can go to nobody but the fee recipient.
contract Deposit {
    /// The highest fee a deposit can be created with: 5%.
    uint256 public constant MAX_FEE_BPS = 500;
    uint256 private constant BPS = 10_000;
    /// Gas a native fee payment may use. A fee recipient that needs more, or burns all it is given, only gets its
    /// fee deferred; it cannot make the merchant's sweep run out of gas.
    uint256 private constant FEE_GAS = 50_000;

    address public immutable factory;
    address public immutable merchant;
    address public immutable feeRecipient;
    uint256 public immutable feeBps;

    /// Fees that were charged but could not be paid out yet. The zero address is the native coin.
    mapping(address asset => uint256) public deferredFee;

    bool private transient entered;

    error NotFactory();
    error InvalidTerms();
    error Reentered();
    error MerchantPaymentFailed();
    error FeePaymentFailed();

    modifier onlyFactory() {
        if (msg.sender != factory) revert NotFactory();
        if (entered) revert Reentered();
        entered = true;
        _;
        entered = false;
    }

    constructor(address merchant_, address feeRecipient_, uint256 feeBps_) {
        // One way to write "no fee", so equal terms always give equal addresses.
        if (merchant_ == address(0) || feeBps_ > MAX_FEE_BPS || (feeBps_ == 0) != (feeRecipient_ == address(0))) {
            revert InvalidTerms();
        }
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
    function sweep(address asset) external onlyFactory returns (uint256 net, uint256 fee, bool feePaid) {
        uint256 amount = available(asset);
        if (amount == 0) return (0, 0, true);
        // Rounds down, in the merchant's favour. Cannot overflow in practice; checked arithmetic reverts if it would.
        fee = amount * feeBps / BPS;
        net = amount - fee;
        // Owed before any external call, so nothing can see it as available.
        if (fee != 0) deferredFee[asset] += fee;
        if (!_send(asset, merchant, net, gasleft())) revert MerchantPaymentFailed();
        feePaid = fee == 0 || _payFee(asset, fee);
    }

    /// Pays the deferred fee of `asset` to the fee recipient, or reverts.
    function claimFee(address asset) external onlyFactory returns (uint256 amount) {
        amount = deferredFee[asset];
        if (amount != 0 && !_payFee(asset, amount)) revert FeePaymentFailed();
    }

    function _payFee(address asset, uint256 amount) private returns (bool paid) {
        deferredFee[asset] -= amount;
        paid = _send(asset, feeRecipient, amount, asset == address(0) ? FEE_GAS : gasleft());
        if (!paid) deferredFee[asset] += amount;
    }

    function _balance(address asset) private view returns (uint256) {
        return asset == address(0) ? address(this).balance : IERC20(asset).balanceOf(address(this));
    }

    /// Sends the native coin or a token. Accepts tokens that return nothing (USDT) and refuses an address without code. At
    /// most one word of return data is copied, so the callee cannot make the caller pay for a huge one.
    function _send(address asset, address to, uint256 amount, uint256 gasLimit) private returns (bool ok) {
        if (asset == address(0)) {
            assembly ("memory-safe") {
                ok := call(gasLimit, to, amount, 0, 0, 0, 0)
            }
            return ok;
        }
        bytes memory data = abi.encodeCall(IERC20.transfer, (to, amount));
        assembly ("memory-safe") {
            mstore(0, 0)
            ok := call(gasLimit, asset, 0, add(data, 32), mload(data), 0, 32)
            switch returndatasize()
            case 0 { ok := and(ok, gt(extcodesize(asset), 0)) }
            default { ok := and(ok, and(gt(returndatasize(), 31), eq(mload(0), 1))) }
        }
    }
}
