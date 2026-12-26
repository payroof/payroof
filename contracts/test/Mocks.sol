// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.8.39;

import {DepositFactory} from "../src/DepositFactory.sol";
import {SweepGuard} from "../src/Deposit.sol";

interface Vm {
    function prank(address sender) external;
    function deal(address account, uint256 balance) external;
    function assume(bool condition) external pure;
    function etch(address target, bytes calldata code) external;
    function expectRevert(bytes4 selector) external;
    function readFile(string calldata path) external view returns (string memory);
}

/// A token in the variants a sweep has to survive.
contract Token {
    event Transfer(address indexed from, address indexed to, uint256 value);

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
        emit Transfer(address(0), to, amount);
    }

    function setBlocked(address account, bool value) external {
        blocked[account] = value;
    }

    function transfer(address to, uint256 amount) external returns (bool) {
        if (blocked[to] && kind == Kind.ReturnsFalse) return false;
        require(!blocked[to], "blocked");
        balanceOf[msg.sender] -= amount;
        // 1% never arrives.
        uint256 credit = kind == Kind.TransferFee ? amount - amount / 100 : amount;
        balanceOf[to] += credit;
        emit Transfer(msg.sender, to, credit);
        if (kind == Kind.NoReturn) {
            assembly ("memory-safe") {
                return(0, 0)
            }
        }
        return true;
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
        try FACTORY.sweep(DepositFactory.Terms(address(this), _feeRecipient, _bps), _namespace, address(0), _indexes) {
            revert("nested batch succeeded");
        } catch (bytes memory reason) {
            require(
                keccak256(reason) == keccak256(abi.encodeWithSelector(SweepGuard.Reentered.selector)),
                "unexpected rejection"
            );
            ++reentries;
        }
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
        if (mood == Mood.BurnGas) {
            // Consume all forwarded gas, even on an uncapped claim, without a billion-step test loop.
            assembly ("memory-safe") {
                invalid()
            }
        }
        if (mood == Mood.HugeReturn) {
            assembly {
                revert(0, 1000000)
            }
        }
    }
}
