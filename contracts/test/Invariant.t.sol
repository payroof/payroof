// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.8.34;

import {Deposit} from "../src/Deposit.sol";
import {DepositFactory} from "../src/DepositFactory.sol";
import {Receiver, Token, Vm} from "./Mocks.sol";

/// Random payments, sweeps, claims and payout failures on a few deposits, for the native coin and a token.
contract Handler {
    Vm private constant VM = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));
    uint256 public constant DEPOSITS = 3;
    uint256 public constant BPS = 250;
    address public constant MERCHANT = address(0xA11CE);
    bytes32 private constant NAMESPACE = keccak256("shop");

    DepositFactory public immutable factory = new DepositFactory();
    Receiver public immutable feeRecipient = new Receiver();
    Token public immutable token = new Token(Token.Kind.Standard);
    mapping(address asset => mapping(uint256 index => uint256)) public paidIn;
    /// The most fee an asset can owe or have paid: each payment is charged at most once.
    mapping(address asset => mapping(uint256 index => uint256)) public charged;
    mapping(address asset => uint256) public claimed;

    function terms() public view returns (DepositFactory.Terms memory) {
        return DepositFactory.Terms(MERCHANT, address(feeRecipient), BPS);
    }

    function deposit(uint256 index) public view returns (Deposit) {
        return Deposit(payable(factory.depositAddress(terms(), NAMESPACE, index)));
    }

    function assetAt(bool native) public view returns (address) {
        return native ? address(0) : address(token);
    }

    function pay(bool native, uint256 seed, uint96 amount) external {
        uint256 index = seed % DEPOSITS;
        address to = address(deposit(index));
        if (native) {
            VM.deal(address(this), amount);
            (bool ok,) = to.call{value: amount, gas: 2300}("");
            require(ok, "payment refused");
        } else {
            token.mint(to, amount);
        }
        paidIn[assetAt(native)][index] += amount;
    }

    function setFailing(bool nativeFails, bool tokenFails, bool burn) external {
        feeRecipient.setMood(nativeFails ? (burn ? Receiver.Mood.BurnGas : Receiver.Mood.Refuse) : Receiver.Mood.Accept);
        token.setBlocked(address(feeRecipient), tokenFails);
    }

    function sweep(bool native, uint8 mask) external {
        uint256[] memory indexes = _indexes(mask);
        uint256[] memory expected = new uint256[](indexes.length);
        address asset = assetAt(native);
        for (uint256 i; i < indexes.length; ++i) {
            Deposit d = deposit(indexes[i]);
            uint256 balance = native ? address(d).balance : token.balanceOf(address(d));
            uint256 owed = address(d).code.length == 0 ? 0 : d.deferredFee(asset);
            expected[i] = balance - owed;
        }
        VM.prank(MERCHANT);
        (DepositFactory.Result[] memory results,) = factory.sweep(terms(), NAMESPACE, asset, indexes);
        for (uint256 i; i < indexes.length; ++i) {
            require(results[i].net + results[i].fee == expected[i], "swept something else than what was available");
            require(results[i].fee == expected[i] * BPS / 10_000, "charged on something else than what was available");
            charged[asset][indexes[i]] += results[i].fee;
        }
    }

    function claim(bool native, uint8 mask) external {
        VM.prank(address(feeRecipient));
        try factory.claimFees(terms(), NAMESPACE, assetAt(native), _indexes(mask)) returns (uint256 total) {
            claimed[assetAt(native)] += total;
        } catch {}
    }

    /// Distinct indexes, chosen by the low bits.
    function _indexes(uint8 mask) private pure returns (uint256[] memory indexes) {
        uint256 count;
        for (uint256 i; i < DEPOSITS; ++i) {
            if (mask >> i & 1 == 1) ++count;
        }
        indexes = new uint256[](count);
        count = 0;
        for (uint256 i; i < DEPOSITS; ++i) {
            if (mask >> i & 1 == 1) indexes[count++] = i;
        }
    }
}

contract InvariantTest {
    Handler private handler;

    function setUp() public {
        handler = new Handler();
    }

    function targetContracts() public view returns (address[] memory targets) {
        targets = new address[](1);
        targets[0] = address(handler);
    }

    /// Every unit paid in is with the merchant, with the fee recipient or still on the deposit, and what is deferred is
    /// covered by the balance: available = balance - deferred, never negative.
    function invariantMoneyIsAccountedFor() public view {
        for (uint256 a; a < 2; ++a) {
            address asset = handler.assetAt(a == 0);
            uint256 paid;
            uint256 charged;
            uint256 held;
            uint256 deferred;
            for (uint256 i; i < handler.DEPOSITS(); ++i) {
                Deposit d = handler.deposit(i);
                uint256 balance = _balance(asset, address(d));
                uint256 owed = address(d).code.length == 0 ? 0 : d.deferredFee(asset);
                require(owed <= balance, "a deferred fee is not covered");
                if (address(d).code.length != 0) {
                    require(d.available(asset) == balance - owed, "available");
                }
                paid += handler.paidIn(asset, i);
                charged += handler.charged(asset, i);
                held += balance;
                deferred += owed;
            }
            uint256 fees = _balance(asset, address(handler.feeRecipient()));
            uint256 merchant = _balance(asset, handler.MERCHANT());
            require(paid == held + fees + merchant, "money appeared or vanished");
            require(fees + deferred == charged, "a fee was paid twice or lost");
            require(charged <= paid * handler.BPS() / 10_000, "charged more than the rate");
        }
    }

    function _balance(address asset, address account) private view returns (uint256) {
        return asset == address(0) ? account.balance : Token(asset).balanceOf(account);
    }
}
