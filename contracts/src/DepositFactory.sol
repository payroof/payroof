// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.9.0;

import {Deposit, IERC20, SweepGuard, validateTerms} from "./Deposit.sol";

/// @title Deploys and sweeps deposits
/// @notice Stateless and without an owner. The caller states the terms; they are part of the deposit's address, so
/// wrong terms only ever lead to another (empty) address. Only the merchant named in the terms can sweep
/// and only the fee recipient named in them can claim deferred fees: a stranger cannot force anybody's payments together.
contract DepositFactory is SweepGuard {
    /// Separates these salts from any other use of the same namespace.
    bytes32 public constant SALT_DOMAIN = keccak256("payroof.deposit.v1");
    /// Hash of the deposit creation code without constructor arguments: lets clients check that a factory
    /// creates the deposits they know.
    bytes32 public constant DEPOSIT_CODE_HASH = keccak256(type(Deposit).creationCode);
    /// Isolate unusually expensive calls in a batch. A merchant can retry a single index without these caps.
    uint256 private constant BATCH_PROBE_GAS = 100_000;
    uint256 private constant BATCH_SWEEP_GAS = 1_000_000;

    struct Terms {
        address merchant;
        address feeRecipient;
        uint256 feeBps;
    }

    enum Status {
        Empty,
        Swept,
        FeeDeferred,
        Failed
    }

    /// Outcome for one address. `net` was sent to the merchant (a token that charges for transfers delivers less).
    struct Result {
        Status status;
        uint256 net;
        uint256 fee;
    }

    event Swept(
        address indexed deposit, address indexed merchant, address indexed asset, uint256 net, uint256 fee, bool feePaid
    );
    event SweepFailed(address indexed deposit, address indexed merchant, address indexed asset);
    event FeeClaimed(address indexed deposit, address indexed feeRecipient, address indexed asset, uint256 amount);

    error NotMerchant();
    error NotFeeRecipient();
    error BalanceUnavailable();

    /// Exercise EIP-1153 at deployment, not for the first time after a deposit has been funded.
    constructor() nonReentrant {}

    /// The address of deposit `index`, deployed or not.
    function depositAddress(Terms calldata terms, bytes32 namespace, uint256 index) public view returns (address) {
        return _address(salt(namespace, index), initCodeHash(terms));
    }

    function salt(bytes32 namespace, uint256 index) public pure returns (bytes32) {
        return keccak256(abi.encode(SALT_DOMAIN, namespace, index));
    }

    /// Hash of the init code: the creation code followed by the terms.
    function initCodeHash(Terms calldata terms) public pure returns (bytes32) {
        return keccak256(_initCode(terms));
    }

    /// Sweeps `asset` (zero: the native coin) from many deposits to the merchant, deploying those that need it. One
    /// failing deposit does not undo the others.
    /// @return results one per index
    /// @return received what the merchant's balance grew by: compare it with the sum of `net`
    function sweep(Terms calldata terms, bytes32 namespace, address asset, uint256[] calldata indexes)
        external
        nonReentrant
        returns (Result[] memory results, uint256 received)
    {
        if (msg.sender != terms.merchant) revert NotMerchant();
        bytes memory initCode = _initCode(terms);
        bytes32 codeHash = keccak256(initCode);
        results = new Result[](indexes.length);
        uint256 before = _merchantBalance(asset);
        for (uint256 i; i < indexes.length; ++i) {
            bytes32 depositSalt = salt(namespace, indexes[i]);
            address deposit = _address(depositSalt, codeHash);
            if (deposit.code.length == 0) {
                // Avoid deploying empty addresses. A failed read is not an empty balance.
                (bool ok, uint256 amount) = _probe(asset, deposit, indexes.length > 1);
                if (!ok) {
                    results[i] = _failed(deposit, asset);
                    continue;
                }
                if (amount == 0) continue;
                address deployed;
                assembly ("memory-safe") {
                    deployed := create2(0, add(initCode, 32), mload(initCode), depositSalt)
                }
                if (deployed == address(0) || deployed != deposit) {
                    results[i] = _failed(deposit, asset);
                    continue;
                }
            }
            results[i] = _sweep(deposit, asset, indexes.length > 1);
        }
        uint256 afterwards = _merchantBalance(asset);
        received = afterwards > before ? afterwards - before : 0;
    }

    /// Pays deferred fees to the fee recipient. Deposits without any are skipped; a failure undoes the call.
    function claimFees(Terms calldata terms, bytes32 namespace, address asset, uint256[] calldata indexes)
        external
        nonReentrant
        returns (uint256 total)
    {
        if (msg.sender != terms.feeRecipient) revert NotFeeRecipient();
        bytes32 codeHash = initCodeHash(terms);
        for (uint256 i; i < indexes.length; ++i) {
            address deposit = _address(salt(namespace, indexes[i]), codeHash);
            if (deposit.code.length == 0) continue;
            uint256 amount = Deposit(payable(deposit)).claimFee(asset);
            if (amount == 0) continue;
            total += amount;
            emit FeeClaimed(deposit, terms.feeRecipient, asset, amount);
        }
    }

    function _failed(address deposit, address asset) private returns (Result memory result) {
        result.status = Status.Failed;
        emit SweepFailed(deposit, msg.sender, asset);
    }

    /// Limit the return copy to one word. A Solidity ABI decoding failure in a try block
    /// would bypass its catch and revert an otherwise successful batch.
    function _probe(address asset, address account, bool batch) private view returns (bool ok, uint256 amount) {
        if (asset == address(0)) return (true, account.balance);
        bytes4 selector = IERC20.balanceOf.selector;
        uint256 limit = batch ? BATCH_PROBE_GAS : gasleft();
        assembly ("memory-safe") {
            // The selector and one ABI word fit in scratch memory. Clear any dirty address bits.
            mstore(0, selector)
            mstore(4, and(account, 0xffffffffffffffffffffffffffffffffffffffff))
            ok := staticcall(limit, asset, 0, 36, 0, 32)
            ok := and(ok, gt(returndatasize(), 31))
            amount := mload(0)
        }
    }

    function _sweep(address deposit, address asset, bool batch) private returns (Result memory result) {
        uint256 limit = batch ? BATCH_SWEEP_GAS : gasleft();
        try Deposit(payable(deposit)).sweep{gas: limit}(asset) returns (uint256 net, uint256 fee, bool feePaid) {
            if (net == 0 && fee == 0) return result;
            result = Result(feePaid ? Status.Swept : Status.FeeDeferred, net, fee);
            emit Swept(deposit, msg.sender, asset, net, fee, feePaid);
        } catch {
            return _failed(deposit, asset);
        }
    }

    function _initCode(Terms calldata terms) private pure returns (bytes memory) {
        validateTerms(terms.merchant, terms.feeRecipient, terms.feeBps);
        // Constructor arguments must each occupy one full ABI word, even in packed output.
        return abi.encodePacked(
            type(Deposit).creationCode,
            uint256(uint160(terms.merchant)),
            uint256(uint160(terms.feeRecipient)),
            terms.feeBps
        );
    }

    function _address(bytes32 depositSalt, bytes32 codeHash) private view returns (address) {
        return
            address(uint160(uint256(keccak256(abi.encodePacked(bytes1(0xff), address(this), depositSalt, codeHash)))));
    }

    /// Without both merchant balance reads the batch cannot report a reliable receipt.
    function _merchantBalance(address asset) private view returns (uint256 amount) {
        bool ok;
        (ok, amount) = _probe(asset, msg.sender, false);
        if (!ok) revert BalanceUnavailable();
    }
}
