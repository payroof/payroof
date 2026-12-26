// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.8.34;

import {DepositFactory} from "../src/DepositFactory.sol";

interface Vm {
    function prank(address sender) external;
    function deal(address account, uint256 balance) external;
    function assume(bool condition) external pure;
    function etch(address target, bytes calldata code) external;
    function readFile(string calldata path) external view returns (string memory);
}

/// A token in the variants a sweep has to survive.
contract Token {
    enum Kind {
        Standard,
        NoReturn,
        ReturnsFalse,
        TransferFee
    }

    Kind public immutable kind;
    mapping(address => uint256) public balanceOf;
    /// Like an issuer's blacklist: a transfer to a blocked account fails.
    mapping(address => bool) public blocked;

    constructor(Kind kind_) {
        kind = kind_;
    }

    function mint(address to, uint256 amount) external {
        balanceOf[to] += amount;
    }

    function setBlocked(address account, bool value) external {
        blocked[account] = value;
    }

    function transfer(address to, uint256 amount) external {
        if (blocked[to] && kind == Kind.ReturnsFalse) _return(0);
        require(!blocked[to], "blocked");
        balanceOf[msg.sender] -= amount;
        // 1% never arrives.
        balanceOf[to] += kind == Kind.TransferFee ? amount - amount / 100 : amount;
        if (kind != Kind.NoReturn) _return(1);
    }

    function _return(uint256 value) private pure {
        assembly ("memory-safe") {
            mstore(0, value)
            return(0, 32)
        }
    }
}

/// Calls back into the factory while a sweep is paying it.
contract ReentrantMerchant {
    DepositFactory private immutable FACTORY;
    bytes32 private _namespace;
    address private _feeRecipient;
    uint256 private _bps;
    uint256[] private _indexes;
    uint256 public reentries;

    constructor(DepositFactory factory) {
        FACTORY = factory;
    }

    function sweep(address feeRecipient, uint256 bps, bytes32 namespace, uint256[] calldata indexes)
        external
        returns (DepositFactory.Result[] memory results, uint256 received)
    {
        (_namespace, _feeRecipient, _bps, _indexes) = (namespace, feeRecipient, bps, indexes);
        return FACTORY.sweep(DepositFactory.Terms(address(this), feeRecipient, bps), namespace, address(0), indexes);
    }

    receive() external payable {
        if (reentries++ > 3) return;
        FACTORY.sweep(DepositFactory.Terms(address(this), _feeRecipient, _bps), _namespace, address(0), _indexes);
    }
}

/// Accepts, refuses or burns gas on a native payment, as told.
contract Receiver {
    enum Mood {
        Accept,
        Refuse,
        BurnGas,
        HugeReturn
    }

    Mood public mood;

    function setMood(Mood mood_) external {
        mood = mood_;
    }

    receive() external payable {
        if (mood == Mood.Refuse) revert("no");
        if (mood == Mood.BurnGas) while (true) {}
        if (mood == Mood.HugeReturn) {
            assembly {
                revert(0, 1000000)
            }
        }
    }
}
